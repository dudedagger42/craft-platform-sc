//! FieldCraft as a Craft add-in (private trial): a FieldCraft workspace in SolidCraft for quick
//! stress and airflow checks on a body. The host draws the ribbon (Setup, Flow, Solve, Results),
//! the study's browser tree on the left and the selected item's properties on the right; results
//! are coloured on the body in the host's view. "Open in FieldCraft" hands the study to the full
//! app for everything beyond a quick check.

mod duct;
mod field;
mod flow;
mod goals;
mod handoff;
mod streamlines;
mod stress;
mod vectors;

use craft_addin::craft_channel::commands::CommandSpec;
use craft_addin::craft_channel::design::{self, Bodies, Body, FacePick, PointPick, Selection, Show};
use craft_addin::craft_channel::goals::{self as goalmsg, Parameter, Parameters};
use craft_addin::craft_channel::message::Failure;
use craft_addin::craft_channel::message::core::{Product, Ready, Requirement};
use craft_addin::craft_channel::overlay;
use craft_addin::craft_channel::ui::{self, ModuleDecl};
use craft_addin::craft_channel::workspace::{self, Panel, RibbonCommand, RibbonGroup, RibbonTab, Workspace, Zone};
use craft_addin::{Addin, Context, Value, json, node, refuse, requirement, serve};

const TREE: &str = "fieldcraft.tree";
const PROPS: &str = "fieldcraft.properties";

fn tid(path: &str) -> String {
    format!("{TREE}/{path}")
}

fn pid(path: &str) -> String {
    format!("{PROPS}/{path}")
}

#[derive(Clone, Copy, PartialEq)]
enum Analysis {
    Stress,
    Flow,
    Duct,
}

impl Analysis {
    fn kind(self) -> goals::Kind {
        match self {
            Analysis::Stress => goals::Kind::Stress,
            Analysis::Flow => goals::Kind::Flow,
            Analysis::Duct => goals::Kind::Duct,
        }
    }
}

enum Outcome {
    Stress(stress::Solved),
    Flow(flow::Solved),
    Duct(duct::Solved),
}

/// The study item whose properties are shown.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Item {
    Body,
    Material,
    Fixed,
    Load,
    Stream,
    Duct,
    Solve,
    Goals,
    Result,
}

impl Item {
    const ALL: [(Item, &'static str); 9] = [
        (Item::Body, "body"),
        (Item::Material, "material"),
        (Item::Fixed, "fixed"),
        (Item::Load, "load"),
        (Item::Stream, "stream"),
        (Item::Duct, "duct"),
        (Item::Solve, "solve"),
        (Item::Goals, "goals"),
        (Item::Result, "result"),
    ];
    fn key(self) -> &'static str {
        Item::ALL.iter().find(|(i, _)| *i == self).map_or("body", |(_, k)| k)
    }
    fn of(key: &str) -> Option<Item> {
        Item::ALL.iter().find(|(_, k)| *k == key).map(|(i, _)| *i)
    }
}

struct FieldCraft {
    bodies: Vec<Body>,
    path: Option<String>,
    selection: Vec<FacePick>,
    /// The points picked on bodies (design 0.2): where Picked point streamlines start.
    picked: Vec<PointPick>,
    analysis: Analysis,
    body: Option<String>,
    stress: stress::Study,
    flow: flow::Study,
    duct: duct::Study,
    outcome: Option<(String, u64, Outcome)>,
    /// Which result is coloured: 0 = von Mises or pressure, 1 = displacement or speed.
    show: usize,
    selected: Item,
    status: String,
    problem: Option<String>,
    /// The Goals step, the design's parameters the host listed, and the run's table.
    goal_study: goals::Study,
    parameters: Vec<Parameter>,
    run: goals::Run,
    /// The host serves `goals@0` (negotiated optional).
    goals_ok: bool,
    /// The streamlines' Results rows.
    streams: streamlines::Settings,
    vectors: vectors::Settings,
    /// The host serves `overlay@0` (negotiated optional): without it there are no streamlines.
    overlay: bool,
    /// Raised when the add-in itself changes a value field (a new body list), never for the
    /// user's own edits.
    revision: u64,
}

fn tab(name: &str, groups: &[(&str, &[(&str, &str, &str)])]) -> RibbonTab {
    RibbonTab {
        name: name.into(),
        groups: groups
            .iter()
            .map(|(g, cmds)| RibbonGroup {
                name: (*g).into(),
                commands: cmds.iter().map(|(c, t, i)| RibbonCommand { command: (*c).into(), title: (*t).into(), icon: (*i).into() }).collect(),
            })
            .collect(),
    }
}

/// The workspace as `workspace.list` answers it; `addin.json` carries the same copy.
fn study_workspace() -> Workspace {
    Workspace {
        id: "study".into(),
        name: "FieldCraft".into(),
        icon: "fieldcraft".into(),
        ribbon: vec![
            tab(
                "Setup",
                &[
                    ("Study", &[("stress-study", "Stress", "mesh_body"), ("flow-study", "Airflow", "airfoil")]),
                    ("Material", &[("material", "Material", "material")]),
                    ("Supports", &[("fixed", "Fixed", "constraint_mate")]),
                    ("Loads", &[("force", "Force", "presspull"), ("pressure", "Pressure", "offset_face")]),
                ],
            ),
            tab("Flow", &[("Flow", &[("free-stream", "Free stream", "airfoil"), ("duct", "Duct", "pipe")])]),
            tab("Solve", &[("Solve", &[("solve", "Solve", "timeline_play")])]),
            tab("Goals", &[("Goals", &[("goals-run", "Run goals", "timeline_play"), ("goals-apply", "Apply best", "check")])]),
            tab(
                "Results",
                &[
                    ("Stress", &[("show-stress", "Stress", "curvature_map"), ("show-displacement", "Displacement", "draft_analysis")]),
                    ("Flow", &[("show-pressure", "Pressure", "zebra"), ("show-velocity", "Velocity", "iso_analysis")]),
                    ("FieldCraft", &[("open", "Open in FieldCraft", "window_other")]),
                ],
            ),
        ],
        panels: vec![Panel { module: TREE.into(), zone: Zone::Left }, Panel { module: PROPS.into(), zone: Zone::Right }],
    }
}

const COMMANDS: [(&str, &str, bool); 18] = [
    ("stress-study", "Stress study", false),
    ("flow-study", "Airflow study", false),
    ("material", "Material", false),
    ("fixed", "Fixed support", false),
    ("force", "Force", false),
    ("pressure", "Pressure", false),
    ("free-stream", "Free stream", false),
    ("duct", "Duct flow", false),
    ("solve", "Solve", true),
    ("show-stress", "Show stress", false),
    ("show-displacement", "Show displacement", false),
    ("show-pressure", "Show pressure", false),
    ("show-velocity", "Show velocity", false),
    ("open", "Open in FieldCraft", false),
    ("trace", "Trace streamlines", false),
    // The host runs and applies a goals run; the add-in only lists the commands for its ribbon.
    ("goals-run", "Run goals", false),
    ("goals-apply", "Apply best", false),
    ("select", "Select a study item", false),
];

impl FieldCraft {
    fn new() -> Self {
        FieldCraft {
            bodies: Vec::new(),
            path: None,
            selection: Vec::new(),
            picked: Vec::new(),
            analysis: Analysis::Stress,
            body: None,
            stress: stress::Study::default(),
            flow: flow::Study::default(),
            duct: duct::Study::default(),
            outcome: None,
            show: 0,
            selected: Item::Body,
            status: "Set up the study from the ribbon, then Solve.".into(),
            problem: None,
            revision: 1,
            goal_study: goals::Study::default(),
            parameters: Vec::new(),
            run: goals::Run::default(),
            goals_ok: false,
            streams: streamlines::Settings::default(),
            vectors: vectors::Settings::default(),
            overlay: false,
        }
    }

    fn body(&self) -> Option<&Body> {
        self.body.as_ref().and_then(|name| self.bodies.iter().find(|b| &b.name == name)).or_else(|| self.bodies.first())
    }

    fn picked_on_body(&self) -> Result<Vec<String>, Failure> {
        let body = self.body().ok_or_else(|| refuse("fieldcraft.no_body", "The design has no closed solid body to check.", "body"))?;
        let faces: Vec<u32> = self.selection.iter().filter(|p| p.body == body.name).map(|p| p.face).collect();
        if faces.is_empty() {
            return Err(refuse("fieldcraft.no_faces", &format!("Select one or more faces of {} first.", body.name), "faces"));
        }
        Ok(stress::names_of(body, &faces))
    }

    fn faces_text(faces: &[String]) -> String {
        match faces.len() {
            0 => "none".into(),
            1 => "1 face".into(),
            n => format!("{n} faces"),
        }
    }

    fn load_text(&self) -> String {
        let s = &self.stress;
        match s.load {
            stress::LoadKind::Force => {
                let [x, y, z] = s.force;
                format!("Force ({x:.0}, {y:.0}, {z:.0}) N on {}", Self::faces_text(&s.loaded))
            }
            stress::LoadKind::Pressure => format!("Pressure {:.2} MPa on {}", s.pressure, Self::faces_text(&s.loaded)),
        }
    }

    fn result_text(&self) -> Option<String> {
        match &self.outcome {
            Some((_, _, Outcome::Stress(r))) => {
                Some(r.peak_stress.as_ref().map_or_else(|| "Solved".into(), |(peak, _)| format!("Peak von Mises {peak:.1} MPa")))
            }
            Some((_, _, Outcome::Flow(r))) => Some(format!("Pressure drag {}", r.drag_text())),
            Some((_, _, Outcome::Duct(r))) => Some(format!("Pressure drop {:.4} Pa", r.pressure_drop)),
            None => None,
        }
    }

    /// The study's browser tree: one row per item, the selected one marked.
    fn tree(&self) -> Value {
        let row = |item: Item, label: String| {
            let mark = if self.selected == item { "▸ " } else { "   " };
            node::action(&tid(item.key()), &format!("{mark}{label}"), "fieldcraft.select", None)
        };
        let study = match self.analysis {
            Analysis::Stress => "Stress check (static, linear)",
            Analysis::Flow => "Airflow check (free stream)",
            Analysis::Duct => "Duct check (internal flow)",
        };
        let mut rows = vec![node::heading(&tid("study"), study)];
        let body = self.body().map_or_else(|| "no closed body".into(), |b| b.name.clone());
        rows.push(row(Item::Body, format!("Body: {body}")));
        match self.analysis {
            Analysis::Stress => {
                let mat = stress::MATERIALS.get(self.stress.material).map_or("Steel", |m| m.label);
                rows.push(row(Item::Material, format!("Material: {mat}")));
                rows.push(node::heading(&tid("supports"), "Supports"));
                rows.push(row(Item::Fixed, format!("Fixed: {}", Self::faces_text(&self.stress.fixed))));
                rows.push(node::heading(&tid("loads"), "Loads"));
                rows.push(row(Item::Load, self.load_text()));
            }
            Analysis::Flow => {
                rows.push(node::heading(&tid("flow"), "Flow"));
                let dir = flow::DIRECTIONS.get(self.flow.direction).map_or("+X", |d| d.1);
                rows.push(row(Item::Stream, format!("Free stream: {} m/s along {dir}", self.flow.speed)));
            }
            Analysis::Duct => {
                rows.push(node::heading(&tid("duct_heading"), "Duct"));
                let d = &self.duct;
                rows.push(row(Item::Duct, format!("Inlet {}, outlet {}, {} m/s", Self::faces_text(&d.inlet), Self::faces_text(&d.outlet), d.speed)));
            }
        }
        rows.push(node::heading(&tid("solution"), "Solution"));
        rows.push(row(Item::Solve, "Solve settings".into()));
        rows.push(node::heading(&tid("goals_heading"), "Goals"));
        rows.push(row(Item::Goals, self.goal_study.summary()));
        rows.push(node::heading(&tid("results"), "Results"));
        match self.result_text() {
            Some(text) => rows.push(row(Item::Result, text)),
            None => rows.push(node::body(&tid("noresult"), "Not solved yet.")),
        }
        node::section(TREE, None, rows)
    }

    fn properties(&self) -> Value {
        let mut rows = Vec::new();
        match self.selected {
            Item::Body => {
                let names: Vec<(&str, &str)> = self.bodies.iter().map(|b| (b.name.as_str(), b.name.as_str())).collect();
                match self.body() {
                    Some(body) => {
                        rows.push(node::choice(&pid("body"), "Body", &names, &body.name, self.revision));
                        rows.push(node::readout(&pid("faces"), "Faces", &body.faces.len().to_string()));
                    }
                    None => rows.push(node::notice(&pid("nobody"), "info", "The design has no closed solid body yet.")),
                }
            }
            Item::Material => {
                let mats: Vec<(&str, &str)> = stress::MATERIALS.iter().map(|m| (m.id, m.label)).collect();
                let current = stress::MATERIALS.get(self.stress.material).map_or("steel", |m| m.id);
                rows.push(node::choice(&pid("material"), "Material", &mats, current, 1));
                if let Some(m) = stress::MATERIALS.get(self.stress.material) {
                    let text = format!("E {:.1} GPa, ν {:.2}, typical handbook values, not a certified grade", m.young / 1e9, m.poisson);
                    rows.push(node::body(&pid("material_note"), &text));
                }
            }
            Item::Fixed => {
                rows.push(node::readout(&pid("fixed"), "Fixed faces", &Self::faces_text(&self.stress.fixed)));
                rows.push(node::action(&pid("fixed_use"), "Use selected faces", "fieldcraft.fixed", None));
                rows.push(node::body(&pid("fixed_help"), "The faces are held in place: no movement in any direction."));
            }
            Item::Load => {
                let s = &self.stress;
                let kind = if s.load == stress::LoadKind::Force { "force" } else { "pressure" };
                rows.push(node::choice(&pid("load_kind"), "Load", &[("force", "Total force"), ("pressure", "Pressure")], kind, 1));
                if s.load == stress::LoadKind::Force {
                    for (k, axis) in ["fx", "fy", "fz"].iter().enumerate() {
                        let label = format!("F{}", axis[1..].to_uppercase());
                        rows.push(node::number_field(&pid(axis), &label, s.force[k], Some("N"), None, None, 1));
                    }
                } else {
                    rows.push(node::number_field(&pid("pressure"), "Pressure", s.pressure, Some("MPa"), None, None, 1));
                }
                rows.push(node::readout(&pid("loaded"), "Loaded faces", &Self::faces_text(&s.loaded)));
                rows.push(node::action(&pid("loaded_use"), "Use selected faces", "fieldcraft.loaded", None));
            }
            Item::Stream => {
                let f = &self.flow;
                let dirs: Vec<(&str, &str)> = flow::DIRECTIONS.to_vec();
                rows.push(node::choice(&pid("direction"), "Air flows along", &dirs, flow::DIRECTIONS.get(f.direction).map_or("+x", |d| d.0), 1));
                rows.push(node::number_field(&pid("speed"), "Air speed", f.speed, Some("m/s"), Some(0.1), Some(100.0), 1));
                rows.push(node::body(&pid("stream_help"), "Air at 20 °C around the body in a box of free stream."));
            }
            Item::Duct => {
                let d = &self.duct;
                rows.push(node::readout(&pid("inlet"), "Inlet face", &Self::faces_text(&d.inlet)));
                rows.push(node::action(&pid("inlet_use"), "Use selected faces as inlet", "fieldcraft.inlet", None));
                rows.push(node::readout(&pid("outlet"), "Outlet face", &Self::faces_text(&d.outlet)));
                rows.push(node::action(&pid("outlet_use"), "Use selected faces as outlet", "fieldcraft.outlet", None));
                rows.push(node::number_field(
                    &pid("duct_speed"),
                    "Inlet speed",
                    d.speed,
                    Some("m/s"),
                    Some(duct::MIN_SPEED),
                    Some(duct::MAX_SPEED),
                    1,
                ));
                rows.push(node::body(
                    &pid("duct_help"),
                    "The body is the air: pick its two opposite flat end faces. Air at 20 °C enters at the inlet speed; the pressure drop is the inlet's mean minus the outlet's (gauge).",
                ));
            }
            Item::Solve => match self.analysis {
                Analysis::Stress => {
                    let fine: Vec<(&str, &str)> = stress::FINENESS.iter().map(|f| (f.0, f.1)).collect();
                    let current = stress::FINENESS.get(self.stress.fineness).map_or("medium", |f| f.0);
                    rows.push(node::choice(&pid("fineness"), "Grid", &fine, current, 1));
                    rows.push(node::action(&pid("run"), "Solve", "fieldcraft.solve", None));
                }
                Analysis::Flow | Analysis::Duct => {
                    let res: Vec<(&str, &str)> = flow::RESOLUTION.iter().map(|r| (r.0, r.1)).collect();
                    let resolution = if self.analysis == Analysis::Duct { self.duct.resolution } else { self.flow.resolution };
                    let current = flow::RESOLUTION.get(resolution).map_or("32", |r| r.0);
                    rows.push(node::choice(&pid("resolution"), "Grid", &res, current, 1));
                    rows.push(node::action(&pid("run"), "Solve", "fieldcraft.solve", None));
                }
            },
            Item::Goals => self.goal_rows(&mut rows),
            Item::Result => self.result_rows(&mut rows),
        }
        rows.push(node::separator(&pid("sep")));
        if let Some(problem) = &self.problem {
            rows.push(node::notice(&pid("problem"), "warning", problem));
        }
        rows.push(node::readout(&pid("status"), "Status", &self.status));
        let title = match self.selected {
            Item::Body => "Body",
            Item::Material => "Material",
            Item::Fixed => "Fixed support",
            Item::Load => "Load",
            Item::Stream => "Free stream",
            Item::Duct => "Duct",
            Item::Solve => "Solve",
            Item::Goals => "Goals",
            Item::Result => "Result",
        };
        node::section(PROPS, None, {
            let mut all = vec![node::heading(&pid("title"), title)];
            all.extend(rows);
            all
        })
    }

    /// The Goals step: what to change, how, and what the result must meet. SolidCraft runs it.
    fn goal_rows(&self, rows: &mut Vec<Value>) {
        if !self.goals_ok {
            rows.push(node::notice(&pid("goals_need"), "info", "Goals need a host with goals support."));
            return;
        }
        let g = &self.goal_study;
        let params: Vec<(String, String)> =
            self.parameters.iter().map(|p| (p.name.clone(), format!("{} = {} {}", p.name, p.value, p.unit))).collect();
        if params.is_empty() {
            rows.push(node::body(&pid("goal_noparams"), "The design has no parameters the host listed yet."));
        } else {
            let opts: Vec<(&str, &str)> = params.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            let mut pick = node::choice(&pid("goal_param"), "Change", &opts, g.parameter.as_deref().unwrap_or(""), 1);
            if g.parameter.is_none() {
                // Nothing chosen yet: an empty selection (an id that is no option fails the host's check).
                pick["kind"]["value"]["value"] = json!({ "choice": [] });
            }
            rows.push(pick);
        }
        rows.push(node::choice(
            &pid("goal_mode"),
            "How",
            &[("sweep", "Sweep"), ("seek", "Seek")],
            if g.mode == goals::ModeKind::Sweep { "sweep" } else { "seek" },
            1,
        ));
        if g.mode == goals::ModeKind::Sweep {
            rows.push(node::number_field(&pid("goal_from"), "From", g.from, None, None, None, 1));
            rows.push(node::number_field(&pid("goal_to"), "To", g.to, None, None, None, 1));
            rows.push(node::number_field(&pid("goal_steps"), "Points", f64::from(g.steps), None, Some(1.0), Some(goalmsg::MAX_POINTS as f64), 1));
        } else {
            rows.push(node::number_field(&pid("goal_lo"), "Low", g.lo, None, None, None, 1));
            rows.push(node::number_field(&pid("goal_hi"), "High", g.hi, None, None, None, 1));
            let prefer = if g.prefer == goalmsg::Prefer::Min { "min" } else { "max" };
            rows.push(node::choice(&pid("goal_prefer"), "When met everywhere, take", &[("min", "the low end"), ("max", "the high end")], prefer, 1));
        }
        let offered = goals::outputs_for(self.analysis.kind());
        let outs: Vec<(&str, &str)> = offered.iter().filter_map(|&i| goals::OUTPUTS.get(i)).map(|o| (o.0, goals::short_label(o.0, o.1))).collect();
        let current =
            goals::OUTPUTS.get(g.output).filter(|_| offered.contains(&g.output)).or_else(|| offered.first().and_then(|&i| goals::OUTPUTS.get(i)));
        rows.push(node::choice(&pid("goal_output"), "Goal", &outs, current.map_or("max_von_mises", |o| o.0), 1));
        let rels: Vec<(&str, &str)> = goals::RELATIONS.iter().map(|r| (r.0, r.1)).collect();
        rows.push(node::choice(&pid("goal_rel"), "Must be", &rels, goals::RELATIONS.get(g.relation).map_or("<", |r| r.0), 1));
        rows.push(node::number_field(&pid("goal_target"), "Target", g.target, Some(g.unit()), None, None, 1));
        rows.push(node::body(&pid("goal_help"), "Run it from SolidCraft's Goals step; each point re-solves the design with the parameter changed."));
        self.run_rows(rows);
    }

    /// The table of the last run (at most 25 rows) and its best point.
    fn run_rows(&self, rows: &mut Vec<Value>) {
        let unit = self.goal_study.unit();
        for p in self.run.points.iter().take(goals::MAX_ROWS) {
            rows.push(node::readout(
                &pid(&format!("run{}", p.index)),
                &format!("{} = {:.4}", self.run.plan.as_ref().map_or("value", |pl| pl.parameter.as_str()), p.value),
                &goals::row_text(p, unit),
            ));
        }
        if let Some(end) = &self.run.end {
            if let Some(b) = &self.run.points.iter().find(|p| end.best.as_ref().is_some_and(|b| b.index == p.index)) {
                rows.push(node::readout(&pid("run_best"), "Best", &format!("{:.4}: {}", b.value, goals::row_text(b, unit))));
            }
            rows.push(node::readout(
                &pid("run_end"),
                "Run ended",
                &format!("{:?}, {:?}{}", end.status, end.reason, end.message.as_deref().map_or(String::new(), |m| format!(" ({m})"))),
            ));
        }
    }

    fn result_rows(&self, rows: &mut Vec<Value>) {
        match &self.outcome {
            Some((_, _, Outcome::Stress(r))) => {
                if let Some((peak, face)) = &r.peak_stress {
                    rows.push(node::readout(&pid("peak"), "Peak von Mises", &format!("{peak:.1} MPa ({face})")));
                }
                if let Some(d) = r.peak_displacement {
                    rows.push(node::readout(&pid("travel"), "Max displacement", &format!("{d:.4} mm")));
                }
                let mag = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                rows.push(node::readout(&pid("balance"), "Applied / reaction", &format!("{:.1} N / {:.1} N", mag(r.applied), mag(r.reaction))));
                rows.push(node::readout(&pid("solved"), "Solved", &format!("{} in {:.1} s", r.unknowns, r.seconds)));
                rows.push(node::choice(&pid("show"), "Colour by", &[("0", "von Mises stress"), ("1", "Displacement")], &self.show.to_string(), 1));
                self.vector_rows(rows, "Displacement arrows at the mesh vertices.");
                for (i, w) in r.warnings.iter().take(4).enumerate() {
                    rows.push(node::notice(&pid(&format!("warn{i}")), "warning", w));
                }
            }
            Some((_, _, Outcome::Flow(r))) => {
                rows.push(node::readout(&pid("drag"), "Pressure drag", &r.drag_text()));
                let max_speed = r.speed.iter().flatten().fold(0.0_f32, |a, b| a.max(*b));
                rows.push(node::readout(&pid("maxspeed"), "Fastest near the wall", &format!("{max_speed:.1} m/s")));
                rows.push(node::readout(&pid("re"), "Reynolds number", &format!("{:.0}", r.reynolds)));
                rows.push(node::readout(
                    &pid("solved"),
                    "Solved",
                    &format!("{:.1} M cells, {} steps, {:.0} s on {}", r.cells as f64 / 1e6, r.steps, r.seconds, r.backend),
                ));
                rows.push(node::choice(
                    &pid("show"),
                    "Colour by",
                    &[("0", "Pressure (Cp)"), ("1", "Speed near the wall")],
                    &self.show.to_string(),
                    1,
                ));
                self.streamline_rows(rows);
                self.vector_rows(rows, "Air velocity just off the body's surface.");
                for (i, w) in r.warnings.iter().take(4).enumerate() {
                    rows.push(node::notice(&pid(&format!("warn{i}")), "warning", w));
                }
            }
            Some((_, _, Outcome::Duct(r))) => {
                rows.push(node::readout(
                    &pid("dp"),
                    "Pressure drop",
                    &format!("{:.4} Pa (inlet {:.4} minus outlet {:.4})", r.pressure_drop, r.inlet_pressure, r.outlet_pressure),
                ));
                rows.push(node::readout(&pid("mass_flow"), "Mass flow", &format!("{:.4e} kg/s out, {:.4e} kg/s in", r.mass_flow, r.inlet_mass_flow)));
                rows.push(node::readout(&pid("maxspeed"), "Fastest air", &format!("{:.2} m/s", r.max_velocity)));
                rows.push(node::readout(&pid("re"), "Reynolds number", &format!("{:.0}", r.reynolds)));
                rows.push(node::readout(
                    &pid("solved"),
                    "Solved",
                    &format!("{:.2} M cells, {} steps, {:.0} s on {}", r.cells as f64 / 1e6, r.steps, r.seconds, r.backend),
                ));
                rows.push(node::choice(
                    &pid("show"),
                    "Colour by",
                    &[("0", "Pressure (against the outlet)"), ("1", "Speed at the wall")],
                    &self.show.to_string(),
                    1,
                ));
                self.streamline_rows(rows);
                self.vector_rows(rows, "Air velocity just off the duct wall.");
                for (i, w) in r.warnings.iter().take(4).enumerate() {
                    rows.push(node::notice(&pid(&format!("warn{i}")), "warning", w));
                }
            }
            None => rows.push(node::body(&pid("noresult"), "Not solved yet: Solve on the ribbon.")),
        }
        self.run_rows(rows);
    }

    /// The Streamlines section of an airflow result (existing nodes only: `choice`, number, action).
    fn streamline_rows(&self, rows: &mut Vec<Value>) {
        rows.push(node::heading(&pid("streams"), "Streamlines"));
        if !self.overlay {
            rows.push(node::notice(&pid("streams_need"), "info", "Streamlines need a host with overlay support."));
            return;
        }
        let s = &self.streams;
        rows.push(node::choice(&pid("streams_show"), "Show", &[("off", "Off"), ("on", "On")], if s.show { "on" } else { "off" }, 1));
        rows.push(node::number_field(&pid("streams_count"), "Count", s.count as f64, None, Some(8.0), Some(streamlines::MAX_COUNT as f64), 1));
        rows.push(node::choice(&pid("streams_seed"), "Seed from", &streamlines::Seed::ALL, s.seed.key(), 1));
        if s.seed != streamlines::Seed::Inlet {
            let (faces, points) = (self.selection.len(), self.picked.len());
            let what = if s.seed == streamlines::Seed::Face { format!("{faces} face(s) selected") } else { format!("{points} point(s) picked") };
            rows.push(node::body(&pid("streams_seed_n"), &format!("{what}: select on the body, then Trace.")));
        }
        rows.push(node::choice(&pid("streams_colour"), "Colour by", &streamlines::Colour::ALL, s.colour.key(), 1));
        rows.push(node::action(&pid("streams_trace"), "Trace", "fieldcraft.trace", None));
    }

    /// The Vectors section (a result with arrows to show).
    fn vector_rows(&self, rows: &mut Vec<Value>, what: &str) {
        rows.push(node::heading(&pid("vectors"), "Vectors"));
        if !self.overlay {
            rows.push(node::notice(&pid("vectors_need"), "info", "Vectors need a host with overlay support."));
            return;
        }
        let v = &self.vectors;
        rows.push(node::body(&pid("vectors_what"), what));
        rows.push(node::choice(&pid("vectors_show"), "Show", &[("off", "Off"), ("on", "On")], if v.show { "on" } else { "off" }, 1));
        rows.push(node::number_field(
            &pid("vectors_density"),
            "Density",
            v.density as f64,
            None,
            Some(vectors::MIN_DENSITY as f64),
            Some(vectors::MAX_DENSITY as f64),
            1,
        ));
    }

    /// The vectors of the current result as an overlay set, `None` without a result or when off.
    fn vector_set(&self) -> Option<Result<overlay::Set, String>> {
        let (body, revision, outcome) = self.outcome.as_ref().map(|(b, rv, o)| (b, *rv, o))?;
        if !(self.overlay && self.vectors.show) {
            return None;
        }
        Some(match outcome {
            Outcome::Flow(r) => vectors::surface_velocity(&r.kept, body, revision, &self.vectors),
            Outcome::Duct(r) => vectors::surface_velocity(&r.kept, body, revision, &self.vectors),
            Outcome::Stress(r) => match self.bodies.iter().find(|b| &b.name == body) {
                Some(b) => vectors::displacement(b, &r.displacement_vector, revision, &self.vectors),
                None => Err("the body is no longer in the design".into()),
            },
        })
    }

    /// Sends the vectors (or clears them when off or absent).
    fn send_vectors(&mut self, cx: &Context) {
        match self.vector_set() {
            Some(Ok(set)) => {
                if let Err(e) = cx.show_overlay(&set) {
                    self.problem = Some(format!("The vectors could not be sent: {e}"));
                }
            }
            Some(Err(e)) => {
                cx.clear_overlay(Some(vectors::SET_ID));
                self.problem = Some(format!("No vectors: {e}"));
            }
            None => cx.clear_overlay(Some(vectors::SET_ID)),
        }
    }

    /// The streamlines of the current airflow result as an overlay set, `None` without one or
    /// when they are off.
    fn streamline_set(&self) -> Option<Result<overlay::Set, String>> {
        let (body, revision, outcome) = self.outcome.as_ref().map(|(b, rv, o)| (b, *rv, o))?;
        let kept = match outcome {
            Outcome::Flow(r) => &r.kept,
            Outcome::Duct(r) => &r.kept,
            Outcome::Stress(_) => return None,
        };
        (self.overlay && self.streams.show).then(|| match self.seeds(body, kept) {
            Some(seeds) => kept.trace_from(body, revision, &self.streams, seeds),
            None => kept.trace(body, revision, &self.streams),
        })
    }

    /// Seeds from the picked faces or points on `body`, `None` for the inlet. Empty when nothing
    /// is picked (the trace then says so).
    fn seeds(&self, body: &str, kept: &streamlines::Kept) -> Option<Vec<fieldcraft_render::Vec3>> {
        let count = self.streams.count.clamp(1, streamlines::MAX_COUNT);
        let (cell, sign) = (kept.grid.spacing, kept.seed_sign());
        match self.streams.seed {
            streamlines::Seed::Inlet => None,
            streamlines::Seed::Face => {
                let mesh = self.bodies.iter().find(|b| b.name == body);
                let faces: Vec<u32> = self.selection.iter().filter(|p| p.body == body).map(|p| p.face).collect();
                let per = count.div_ceil(faces.len().max(1));
                Some(match mesh {
                    Some(b) => faces.iter().flat_map(|f| streamlines::face_patch(b, *f, per, cell, sign)).take(count).collect(),
                    None => Vec::new(),
                })
            }
            streamlines::Seed::Point => {
                let points: Vec<&PointPick> = self.picked.iter().filter(|p| p.body == body).collect();
                let per = count.div_ceil(points.len().max(1));
                Some(points.iter().flat_map(|p| streamlines::point_patch(p.position, p.normal, per, cell, sign)).take(count).collect())
            }
        }
    }

    /// Sends the streamlines (or clears them when off or absent).
    fn send_streamlines(&mut self, cx: &Context) {
        match self.streamline_set() {
            Some(Ok(set)) => {
                if let Err(e) = cx.show_overlay(&set) {
                    self.problem = Some(format!("The streamlines could not be sent: {e}"));
                }
            }
            Some(Err(e)) => {
                cx.clear_overlay(Some(streamlines::SET_ID));
                self.problem = Some(format!("No streamlines: {e}"));
            }
            None => cx.clear_overlay(Some(streamlines::SET_ID)),
        }
    }

    fn send_values(&self, cx: &Context) {
        let Some((body, revision, outcome)) = &self.outcome else { return };
        let (title, unit, values, symmetric) = match (outcome, self.show) {
            (Outcome::Stress(r), 0) => ("von Mises stress", "MPa", &r.von_mises, false),
            (Outcome::Stress(r), _) => ("Displacement", "mm", &r.displacement, false),
            (Outcome::Flow(r), 0) => ("Pressure coefficient Cp", "", &r.pressure, true),
            (Outcome::Flow(r), _) => ("Speed near the wall", "m/s", &r.speed, false),
            (Outcome::Duct(r), 0) => ("Pressure against the outlet, over the inlet dynamic pressure", "", &r.pressure, false),
            (Outcome::Duct(r), _) => ("Speed at the wall", "m/s", &r.speed, false),
        };
        let mut finite: Vec<f64> = values.iter().flatten().map(|v| f64::from(*v)).filter(|v| v.is_finite()).collect();
        let (low, high) = finite.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        let (low, high) = if !(low <= high) {
            (0.0, 1.0)
        } else if symmetric {
            // A flow's surface pressure has a few extreme points at sharp edges: the ramp spans
            // the 95th percentile of |Cp| so the pattern reads.
            finite.iter_mut().for_each(|v| *v = v.abs());
            finite.sort_by(f64::total_cmp);
            let m = finite.get(finite.len() * 95 / 100).copied().unwrap_or(1.0).max(1e-9);
            (-m, m)
        } else {
            (low.min(0.0), high.max(low + 1e-9))
        };
        let show = Show { body: body.clone(), revision: *revision, title: title.into(), unit: unit.into(), low, high, values: values.clone() };
        cx.notify(design::SHOW, &show);
    }

    fn push(&self, cx: &Context) {
        cx.snapshot(TREE, self.tree());
        cx.snapshot(PROPS, self.properties());
    }

    fn solve(&mut self, cx: &Context) -> Result<(), Failure> {
        let body = self.body().cloned().ok_or_else(|| refuse("fieldcraft.no_body", "The design has no closed solid body to check.", "body"))?;
        self.problem = None;
        self.selected = Item::Solve;
        let started = match self.analysis {
            Analysis::Duct => {
                self.status = "Starting the duct flow...".into();
                self.push(cx);
                let mut last = std::time::Instant::now();
                let study = self.duct.clone();
                let mut report = |fraction: f64, text: &str| {
                    cx.progress(Some(fraction), text);
                    if last.elapsed().as_millis() > 250 {
                        last = std::time::Instant::now();
                        let mut panel = self.properties();
                        if let Some(status) = find_status(&mut panel) {
                            *status = Value::String(format!("{text} ({:.0} %)", fraction * 100.0));
                        }
                        cx.snapshot(PROPS, panel);
                    }
                };
                Outcome::Duct(duct::solve(&body, &study, &|| cx.cancelled(), &mut report)?)
            }
            Analysis::Stress => {
                self.status = "Solving...".into();
                self.push(cx);
                Outcome::Stress(stress::solve(&body, &self.stress, &|| cx.cancelled(), &mut |fraction, text| cx.progress(Some(fraction), text))?)
            }
            Analysis::Flow => {
                self.status = "Starting the flow...".into();
                self.push(cx);
                let mut last = std::time::Instant::now();
                let study = self.flow.clone();
                let mut report = |fraction: f64, text: &str| {
                    cx.progress(Some(fraction), text);
                    if last.elapsed().as_millis() > 250 {
                        last = std::time::Instant::now();
                        let mut panel = self.properties();
                        if let Some(status) = find_status(&mut panel) {
                            *status = Value::String(format!("{text} ({:.0} %)", fraction * 100.0));
                        }
                        cx.snapshot(PROPS, panel);
                    }
                };
                Outcome::Flow(flow::solve(&body, &study, &|| cx.cancelled(), &mut report)?)
            }
        };
        self.status = match &started {
            Outcome::Stress(r) => format!("Done in {:.1} s.", r.seconds),
            Outcome::Flow(r) => format!("Done in {:.0} s.", r.seconds),
            Outcome::Duct(r) => format!("Done in {:.0} s.", r.seconds),
        };
        self.outcome = Some((body.name.clone(), body.revision, started));
        self.show = 0;
        self.selected = Item::Result;
        self.send_values(cx);
        self.send_streamlines(cx);
        self.send_vectors(cx);
        Ok(())
    }

    fn show_result(&mut self, cx: &Context, stress: bool, which: usize) -> Result<(), Failure> {
        let fits = match &self.outcome {
            Some((_, _, Outcome::Stress(_))) => stress,
            Some((_, _, Outcome::Flow(_) | Outcome::Duct(_))) => !stress,
            None => false,
        };
        if !fits {
            let study = if stress { "a stress study" } else { "an airflow or duct study" };
            return Err(refuse("fieldcraft.no_result", &format!("Solve {study} first."), ""));
        }
        self.show = which;
        self.selected = Item::Result;
        self.send_values(cx);
        Ok(())
    }

    /// `goals.plan`: validates the study and keeps the plan for the run's evaluations.
    fn goals_plan(&mut self, params: Value) -> Result<Value, Failure> {
        let req: goalmsg::PlanRequest = serde_json::from_value(params).map_err(|e| refuse("fieldcraft.goals.request", &e.to_string(), ""))?;
        let studies = goals::Studies { stress: &self.stress, flow: &self.flow, duct: &self.duct };
        let plan = goals::plan(&req.run, self.analysis.kind(), &studies, &self.goal_study, &self.parameters, self.body())?;
        self.run = goals::Run { plan: Some(plan.clone()), points: Vec::new(), end: None, grid: None };
        serde_json::to_value(&plan).map_err(|e| refuse("fieldcraft.goals.plan", &e.to_string(), ""))
    }

    /// `goals.evaluate`: solves the request's bodies. The add-in's own bodies and result stay as
    /// they were, so a stopped or finished run leaves the user's last result valid.
    fn goals_evaluate(&mut self, cx: &Context, params: Value) -> Result<Value, Failure> {
        let req: goalmsg::Evaluate = serde_json::from_value(params).map_err(|e| refuse("fieldcraft.goals.request", &e.to_string(), ""))?;
        let plan = self.run.plan.clone().ok_or_else(|| refuse("fieldcraft.goals.no_plan", "No run is planned: plan it first.", "run"))?;
        let name = self.body().map(|b| b.name.clone()).ok_or_else(|| refuse("fieldcraft.no_body", "The study has no body.", "body"))?;
        let studies = goals::Studies { stress: &self.stress, flow: &self.flow, duct: &self.duct };
        let r = goals::evaluate(&req, &plan, &name, &studies, &mut self.run.grid, &|| cx.cancelled(), &mut |f, t| cx.progress(Some(f), t))?;
        serde_json::to_value(&r).map_err(|e| refuse("fieldcraft.goals.evaluate", &e.to_string(), ""))
    }

    fn open_in_fieldcraft(&mut self) -> Result<(), Failure> {
        let body = self.body().cloned().ok_or_else(|| refuse("fieldcraft.no_body", "The design has no closed solid body.", "body"))?;
        let model = stress::model(&body, &self.stress)?;
        let handed = handoff::open(&model, self.path.as_deref())?;
        self.status = match handed.started {
            Some(_) => format!("Opened in FieldCraft: {}", handed.file.display()),
            None => format!("Saved {} (FieldCraft is not installed here; open the file in it)", handed.file.display()),
        };
        Ok(())
    }

    /// Applies the face selection to a support or a load, or says what to select.
    fn use_selection(&mut self, item: Item) -> Result<(), Failure> {
        self.analysis = Analysis::Stress;
        self.selected = item;
        match self.picked_on_body() {
            Ok(faces) if item == Item::Fixed => self.stress.fixed = faces,
            Ok(faces) => self.stress.loaded = faces,
            Err(_) if (item == Item::Fixed && !self.stress.fixed.is_empty()) || (item == Item::Load && !self.stress.loaded.is_empty()) => {}
            Err(f) => {
                self.problem = Some(format!("{} Then Use selected faces.", f.message()));
            }
        }
        Ok(())
    }

    /// The goal's output is one the current study kind can measure.
    fn fit_goal_output(&mut self) {
        let offered = goals::outputs_for(self.analysis.kind());
        if !offered.contains(&self.goal_study.output) {
            self.goal_study.output = offered.first().copied().unwrap_or(0);
        }
    }

    fn command(&mut self, cx: &Context, name: &str) -> Result<(), Failure> {
        self.problem = None;
        match name {
            "stress-study" => {
                self.analysis = Analysis::Stress;
                self.fit_goal_output();
                self.selected = Item::Body;
            }
            "flow-study" | "free-stream" => {
                self.analysis = Analysis::Flow;
                self.fit_goal_output();
                self.selected = Item::Stream;
            }
            "material" => {
                self.analysis = Analysis::Stress;
                self.selected = Item::Material;
            }
            "fixed" => self.use_selection(Item::Fixed)?,
            "force" => {
                self.stress.load = stress::LoadKind::Force;
                self.use_selection(Item::Load)?;
            }
            "pressure" => {
                self.stress.load = stress::LoadKind::Pressure;
                self.use_selection(Item::Load)?;
            }
            "duct" => {
                self.analysis = Analysis::Duct;
                self.fit_goal_output();
                self.selected = Item::Duct;
            }
            "solve" => self.solve(cx)?,
            "show-stress" => self.show_result(cx, true, 0)?,
            "show-displacement" => self.show_result(cx, true, 1)?,
            "show-pressure" => self.show_result(cx, false, 0)?,
            "show-velocity" => self.show_result(cx, false, 1)?,
            "open" => self.open_in_fieldcraft()?,
            "trace" => self.send_streamlines(cx),
            "goals-run" | "goals-apply" => {}
            _ => {}
        }
        Ok(())
    }
}

/// The status readout's value in a panel tree, to update it during a run.
fn find_status(tree: &mut Value) -> Option<&mut Value> {
    let children = tree.pointer_mut("/kind/group/children")?.as_array_mut()?;
    let status = children.iter_mut().find(|c| c.get("id").and_then(Value::as_str) == Some(&pid("status")))?;
    status.pointer_mut("/kind/readout/value/user")
}

fn choice(act: &Value) -> Option<String> {
    node::set_value(act)?.as_array()?.first()?.as_str().map(str::to_owned)
}

fn number(act: &Value) -> Option<f64> {
    node::set_value(act)?.as_f64().filter(|x| x.is_finite())
}

impl Addin for FieldCraft {
    fn product(&self) -> Product {
        Product { id: "fieldcraft".into(), name: "FieldCraft".into(), version: env!("CARGO_PKG_VERSION").into() }
    }

    fn requires(&self) -> Vec<Requirement> {
        vec![
            requirement(ui::NAME, ui::MAJOR, ui::MINOR),
            requirement(design::DESIGN, design::MAJOR, design::MINOR),
            requirement(design::VALUES, design::MAJOR, design::VALUES_MINOR),
            requirement(
                craft_addin::craft_channel::commands::NAME,
                craft_addin::craft_channel::commands::MAJOR,
                craft_addin::craft_channel::commands::MINOR,
            ),
            requirement(workspace::NAME, workspace::MAJOR, workspace::MINOR),
        ]
    }

    fn optional(&self) -> Vec<Requirement> {
        vec![requirement(overlay::OVERLAY, overlay::MAJOR, overlay::MINOR), requirement(goalmsg::GOALS, goalmsg::MAJOR, goalmsg::MINOR)]
    }

    fn ready(&mut self, ready: &Ready) {
        self.overlay = ready.capabilities.iter().any(|c| c.name == overlay::OVERLAY);
        self.goals_ok = ready.capabilities.iter().any(|c| c.name == goalmsg::GOALS);
    }

    fn request(&mut self, cx: &Context, method: &str, params: Value) -> Option<Result<Value, Failure>> {
        match method {
            goalmsg::PLAN => Some(self.goals_plan(params)),
            goalmsg::EVALUATE => Some(self.goals_evaluate(cx, params)),
            _ => None,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        COMMANDS
            .iter()
            .map(|(name, title, cancellable)| CommandSpec {
                name: (*name).into(),
                title: (*title).into(),
                description: String::new(),
                params: json!({"type": "object"}),
                cancellable: *cancellable,
            })
            .collect()
    }

    fn run_command(&mut self, cx: &Context, name: &str, _params: Value) -> Result<Value, Failure> {
        let r = self.command(cx, name);
        if let Err(f) = &r {
            if matches!(f, Failure::Stopped { .. }) {
                self.status = "Stopped; nothing was kept.".into();
            } else {
                self.problem = Some(f.message().to_owned());
                self.status = "Not run.".into();
            }
        }
        r.map(|()| json!({}))
    }

    fn modules(&self) -> Vec<ModuleDecl> {
        vec![
            ModuleDecl { id: TREE.into(), title: "Study".into(), role: "tool_panel".into() },
            ModuleDecl { id: PROPS.into(), title: "Properties".into(), role: "tool_panel".into() },
        ]
    }

    fn workspaces(&self) -> Vec<Workspace> {
        vec![study_workspace()]
    }

    fn describe(&self, module: &str) -> Option<Value> {
        match module {
            TREE => Some(self.tree()),
            PROPS => Some(self.properties()),
            _ => None,
        }
    }

    fn notify(&mut self, cx: &Context, method: &str, params: Value) {
        match method {
            design::BODIES => {
                let Ok(bodies) = serde_json::from_value::<Bodies>(params) else { return };
                self.bodies = bodies.bodies.into_iter().filter(|b| b.check().is_ok()).collect();
                self.path = bodies.path;
                if self.body.as_ref().is_some_and(|name| !self.bodies.iter().any(|b| &b.name == name)) {
                    self.body = None;
                }
                // A result belongs to the mesh it was computed on.
                if let Some((name, revision, _)) = &self.outcome
                    && !self.bodies.iter().any(|b| &b.name == name && b.revision == *revision)
                {
                    self.outcome = None;
                    cx.clear_overlay(None);
                    self.status = "The design changed: solve again.".into();
                }
                self.revision += 1;
                self.push(cx);
            }
            design::SELECTION => {
                if let Ok(s) = serde_json::from_value::<Selection>(params) {
                    self.selection = s.faces;
                    self.picked = s.points;
                }
            }
            goalmsg::PARAMETERS => {
                if let Ok(p) = serde_json::from_value::<Parameters>(params)
                    && p.check().is_ok()
                {
                    // An item picked before keeps its place only if the host still lists it.
                    if self.goal_study.parameter.as_ref().is_some_and(|n| !p.parameters.iter().any(|q| &q.name == n)) {
                        self.goal_study.parameter = None;
                    }
                    self.parameters = p.parameters;
                    self.push(cx);
                }
            }
            goalmsg::POINT => {
                if let Ok(p) = serde_json::from_value::<goalmsg::Point>(params)
                    && self.run.plan.as_ref().is_some_and(|pl| pl.run == p.run)
                    && self.run.points.len() < goals::MAX_ROWS
                {
                    self.run.points.push(p);
                    self.push(cx);
                }
            }
            goalmsg::END => {
                if let Ok(e) = serde_json::from_value::<goalmsg::End>(params)
                    && self.run.plan.as_ref().is_some_and(|pl| pl.run == e.run)
                {
                    self.status = match e.status {
                        goalmsg::EndStatus::Done => format!("Goals: done, {} points.", self.run.points.len()),
                        status => format!("Goals run ended: {status:?}, {:?}.", e.reason),
                    };
                    self.run.end = Some(e);
                    self.push(cx);
                }
            }
            // The host shows a result only while the workspace is open; it is sent again on return.
            workspace::ENTER => {
                self.send_values(cx);
                self.send_streamlines(cx);
                self.send_vectors(cx);
            }
            _ => {}
        }
    }

    fn intent(&mut self, cx: &Context, module: &str, node_id: &str, act: &Value, phase: &str) -> Result<(), Failure> {
        if phase == "cancel" || phase == "live" {
            return Ok(());
        }
        let prefix = if module == TREE { TREE } else { PROPS };
        let Some(path) = node_id.strip_prefix(prefix).and_then(|p| p.strip_prefix('/')) else { return Ok(()) };
        if module == TREE {
            if let Some(item) = Item::of(path).filter(|_| node::is_activate(act)) {
                self.selected = item;
                self.problem = None;
            }
            return Ok(());
        }
        let result = match path {
            "body" => {
                self.body = choice(act);
                Ok(())
            }
            "inlet_use" => self.picked_on_body().map(|f| self.duct.inlet = f),
            "outlet_use" => self.picked_on_body().map(|f| self.duct.outlet = f),
            "duct_speed" => {
                if let Some(v) = number(act) {
                    self.duct.speed = v;
                }
                Ok(())
            }
            "fixed_use" => self.picked_on_body().map(|f| self.stress.fixed = f),
            "loaded_use" => self.picked_on_body().map(|f| self.stress.loaded = f),
            "load_kind" => {
                self.stress.load = if choice(act).as_deref() == Some("pressure") { stress::LoadKind::Pressure } else { stress::LoadKind::Force };
                Ok(())
            }
            "fx" | "fy" | "fz" => {
                let k = usize::from(path.as_bytes().get(1).copied().unwrap_or(b'x') - b'x');
                if let (Some(v), Some(slot)) = (number(act), self.stress.force.get_mut(k)) {
                    *slot = v;
                }
                Ok(())
            }
            "pressure" => {
                if let Some(v) = number(act) {
                    self.stress.pressure = v;
                }
                Ok(())
            }
            "material" => {
                let c = choice(act);
                self.stress.material = stress::MATERIALS.iter().position(|m| Some(m.id) == c.as_deref()).unwrap_or(0);
                Ok(())
            }
            "fineness" => {
                let c = choice(act);
                self.stress.fineness = stress::FINENESS.iter().position(|f| Some(f.0) == c.as_deref()).unwrap_or(1);
                Ok(())
            }
            "direction" => {
                let c = choice(act);
                self.flow.direction = flow::DIRECTIONS.iter().position(|d| Some(d.0) == c.as_deref()).unwrap_or(0);
                Ok(())
            }
            "speed" => {
                if let Some(v) = number(act) {
                    self.flow.speed = v;
                }
                Ok(())
            }
            "resolution" => {
                let c = choice(act);
                self.flow.resolution = flow::RESOLUTION.iter().position(|r| Some(r.0) == c.as_deref()).unwrap_or(1);
                self.duct.resolution = self.flow.resolution;
                Ok(())
            }
            "goal_param" => {
                self.goal_study.parameter = choice(act).filter(|n| !n.is_empty());
                Ok(())
            }
            "goal_mode" => {
                self.goal_study.mode = if choice(act).as_deref() == Some("seek") { goals::ModeKind::Seek } else { goals::ModeKind::Sweep };
                Ok(())
            }
            "goal_prefer" => {
                self.goal_study.prefer = if choice(act).as_deref() == Some("max") { goalmsg::Prefer::Max } else { goalmsg::Prefer::Min };
                Ok(())
            }
            "goal_output" => {
                let c = choice(act);
                self.goal_study.output = goals::OUTPUTS.iter().position(|o| Some(o.0) == c.as_deref()).unwrap_or(0);
                Ok(())
            }
            "goal_rel" => {
                let c = choice(act);
                self.goal_study.relation = goals::RELATIONS.iter().position(|r| Some(r.0) == c.as_deref()).unwrap_or(0);
                Ok(())
            }
            "goal_from" | "goal_to" | "goal_lo" | "goal_hi" | "goal_target" | "goal_steps" => {
                if let Some(v) = number(act) {
                    let g = &mut self.goal_study;
                    match path {
                        "goal_from" => g.from = v,
                        "goal_to" => g.to = v,
                        "goal_lo" => g.lo = v,
                        "goal_hi" => g.hi = v,
                        "goal_target" => g.target = v,
                        _ => g.steps = v.round().clamp(1.0, goalmsg::MAX_POINTS as f64) as u32,
                    }
                }
                Ok(())
            }
            "show" => {
                self.show = if choice(act).as_deref() == Some("1") { 1 } else { 0 };
                self.send_values(cx);
                Ok(())
            }
            "streams_show" => {
                self.streams.show = choice(act).as_deref() == Some("on");
                self.send_streamlines(cx);
                Ok(())
            }
            "streams_count" => {
                if let Some(v) = number(act) {
                    self.streams.count = (v.round() as usize).clamp(8, streamlines::MAX_COUNT);
                    self.send_streamlines(cx);
                }
                Ok(())
            }
            "streams_seed" => {
                if let Some(seed) = choice(act).as_deref().and_then(streamlines::Seed::of) {
                    self.streams.seed = seed;
                    self.send_streamlines(cx);
                    self.push(cx);
                }
                Ok(())
            }
            "vectors_show" => {
                self.vectors.show = choice(act).as_deref() == Some("on");
                self.send_vectors(cx);
                Ok(())
            }
            "vectors_density" => {
                if let Some(v) = number(act) {
                    self.vectors.density = (v.round() as usize).clamp(vectors::MIN_DENSITY, vectors::MAX_DENSITY);
                    self.send_vectors(cx);
                }
                Ok(())
            }
            "streams_colour" => {
                if let Some(c) = choice(act).as_deref().and_then(streamlines::Colour::of) {
                    self.streams.colour = c;
                    self.send_streamlines(cx);
                }
                Ok(())
            }
            "streams_trace" if node::is_activate(act) => {
                self.send_streamlines(cx);
                Ok(())
            }
            "run" if node::is_activate(act) => self.solve(cx),
            _ => Ok(()),
        };
        // A refusal is shown in the panel: the user reads it where they acted.
        if let Err(f) = &result {
            self.problem = Some(f.message().to_owned());
            self.status = "Not run.".into();
            if matches!(f, Failure::Stopped { .. }) {
                self.problem = None;
                self.status = "Stopped; nothing was kept.".into();
            }
            return Ok(());
        }
        if path != "run" {
            self.problem = None;
        }
        Ok(())
    }
}

fn main() -> std::process::ExitCode {
    // The manifest's copy of the workspace is generated from this one (addin.json).
    if std::env::args().nth(1).as_deref() == Some("--workspaces") {
        println!("{}", serde_json::to_string_pretty(&vec![study_workspace()]).unwrap_or_default());
        return std::process::ExitCode::SUCCESS;
    }
    // Links the GPU flow backend; the device itself is opened on the first airflow solve.
    fieldcraft_lbm_gpu::register();
    match serve(FieldCraft::new()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fieldcraft-addin: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_addin::craft_channel::design::Face;

    /// A 100 x 20 x 10 mm bar, six faces 0..5 (x=0, x=100, y=0, y=20, z=0, z=10), per-face
    /// positions as SolidCraft's display mesh has them.
    pub(crate) fn bar() -> Body {
        bar_sized(10.0)
    }

    /// The bar with its height (z) changed: what a rebuild with another parameter value sends.
    pub(crate) fn bar_sized(lz: f64) -> Body {
        block(100.0, 20.0, lz)
    }

    /// A closed box from the origin, six faces F0..F5.
    pub(crate) fn block(lx: f64, ly: f64, lz: f64) -> Body {
        let quads: [([f64; 3], [f64; 3], [f64; 3], [f64; 3], [f64; 3]); 6] = [
            ([0.0, 0.0, 0.0], [0.0, 0.0, lz], [0.0, ly, lz], [0.0, ly, 0.0], [-1.0, 0.0, 0.0]),
            ([lx, 0.0, 0.0], [lx, ly, 0.0], [lx, ly, lz], [lx, 0.0, lz], [1.0, 0.0, 0.0]),
            ([0.0, 0.0, 0.0], [lx, 0.0, 0.0], [lx, 0.0, lz], [0.0, 0.0, lz], [0.0, -1.0, 0.0]),
            ([0.0, ly, 0.0], [0.0, ly, lz], [lx, ly, lz], [lx, ly, 0.0], [0.0, 1.0, 0.0]),
            ([0.0, 0.0, 0.0], [0.0, ly, 0.0], [lx, ly, 0.0], [lx, 0.0, 0.0], [0.0, 0.0, -1.0]),
            ([0.0, 0.0, lz], [lx, 0.0, lz], [lx, ly, lz], [0.0, ly, lz], [0.0, 0.0, 1.0]),
        ];
        let mut body =
            Body { name: "Bar".into(), revision: 1, positions: vec![], normals: vec![], triangles: vec![], tri_face: vec![], faces: vec![] };
        for (f, (a, b, c, d, n)) in quads.iter().enumerate() {
            let base = body.positions.len() as u32 / 3;
            for p in [a, b, c, d] {
                body.positions.extend(p);
                body.normals.extend(n.map(|v| v as f32));
            }
            body.triangles.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
            body.tri_face.extend([f as u32, f as u32]);
            body.faces.push(Face { name: format!("F{f}"), plane_normal: Some(*n) });
        }
        body
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    /// Fixed at x = 0, 1 kN down on x = 100.
    fn cantilever() -> stress::Study {
        stress::Study { fixed: names(&["F0"]), loaded: names(&["F1"]), force: [0.0, 0.0, -1000.0], fineness: 1, ..stress::Study::default() }
    }

    /// The same body with its faces in the opposite order (what a rebuild may do).
    fn renumbered(body: &Body) -> Body {
        let n = body.faces.len() as u32;
        Body { faces: body.faces.iter().rev().cloned().collect(), tri_face: body.tri_face.iter().map(|f| n - 1 - f).collect(), ..body.clone() }
    }

    fn no_duct() -> &'static duct::Study {
        Box::leak(Box::new(duct::Study::default()))
    }

    fn parameter(name: &str) -> Parameter {
        Parameter { name: name.into(), expression: "10".into(), value: 10.0, unit: "mm".into(), source: goalmsg::Source::User }
    }

    fn plan_for(goals_study: &goals::Study) -> Result<goalmsg::Plan, Failure> {
        let (stress, flow) = (cantilever(), flow::Study::default());
        goals::plan(
            "g-1",
            goals::Kind::Stress,
            &goals::Studies { stress: &stress, flow: &flow, duct: no_duct() },
            goals_study,
            &[parameter("arm_t")],
            Some(&bar()),
        )
    }

    /// The studies of a stress run; the airflow one is the default (unused).
    fn studies(stress: &stress::Study) -> goals::Studies<'_> {
        let flow: &'static flow::Study = Box::leak(Box::new(flow::Study::default()));
        goals::Studies { stress, flow, duct: no_duct() }
    }

    /// An airflow study on the CPU scheme (bit-reproducible) with a coarse grid: fast enough for a test.
    fn cpu_flow() -> flow::Study {
        flow::Study { backend: fieldcraft_lbm::backend::Choice::Cpu, cell: Some(0.003), ..flow::Study::default() }
    }

    fn flow_plan(output: goalmsg::Output) -> goalmsg::Plan {
        goalmsg::Plan {
            run: "g-1".into(),
            analysis: goalmsg::Analysis::Flow,
            parameter: "w".into(),
            unit: "mm".into(),
            mode: goalmsg::Mode::Values(vec![10.0, 12.0]),
            cell_mm: Some(3.0),
            goals: vec![goalmsg::Goal {
                id: "g1".into(),
                output,
                relation: goalmsg::Relation::Less,
                target: 100.0,
                unit: String::new(),
                tolerance_pct: None,
                abs_tolerance: None,
            }],
        }
    }

    fn cantilever_study() -> stress::Study {
        cantilever()
    }

    fn goal_study() -> goals::Study {
        goals::Study { parameter: Some("arm_t".into()), ..goals::Study::default() }
    }

    fn evaluate_request(bodies: Vec<Body>) -> goalmsg::Evaluate {
        goalmsg::Evaluate { run: "g-1".into(), index: 0, value: 10.0, expression: "10 mm".into(), bodies, show: None }
    }

    #[test]
    fn the_workspace_matches_the_manifest_and_runs_only_declared_commands() {
        let fc = FieldCraft::new();
        let ws = study_workspace();
        let modules: Vec<String> = fc.modules().into_iter().map(|m| m.id).collect();
        ws.check(&modules).unwrap();
        let names: Vec<String> = fc.commands().into_iter().map(|c| c.name).collect();
        for c in ws.ribbon.iter().flat_map(|t| &t.groups).flat_map(|g| &g.commands) {
            assert!(names.contains(&c.command), "{}", c.command);
        }
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../addin.json")).unwrap();
        assert_eq!(manifest["workspaces"], serde_json::to_value(vec![ws]).unwrap(), "regenerate addin.json with --workspaces");
        // The add-in folder ships FieldCraft's own window icon (assets/app-icon) as its icon.
        assert_eq!(manifest["icon"], "icon.png");
        assert!(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/app-icon/icon-windows.png").is_file());
    }

    /// The host refuses a hello that asks for more than the manifest declares (scope check), so
    /// everything the add-in requires or asks for must be listed in `addin.json`.
    #[test]
    fn the_manifest_declares_every_capability_the_add_in_asks_for() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../addin.json")).unwrap();
        let declared: Vec<(String, u64, u64)> = ["requires", "optional"]
            .iter()
            .flat_map(|k| manifest[*k].as_array().cloned().unwrap_or_default())
            .map(|r| (r["name"].as_str().unwrap_or_default().to_owned(), r["major"].as_u64().unwrap_or(0), r["minor"].as_u64().unwrap_or(0)))
            .collect();
        let fc = FieldCraft::new();
        for r in fc.requires().iter().chain(fc.optional().iter()) {
            assert!(
                declared.iter().any(|(n, major, minor)| *n == r.name && *major == u64::from(r.major) && u64::from(r.minor) <= *minor),
                "addin.json does not declare {}@{}.{}",
                r.name,
                r.major,
                r.minor
            );
        }
    }

    fn collect_ids(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if let (Some(Value::String(id)), true) = (m.get("id"), m.contains_key("kind")) {
                    out.push(id.clone());
                }
                m.values().for_each(|c| collect_ids(c, out));
            }
            Value::Array(a) => a.iter().for_each(|c| collect_ids(c, out)),
            _ => {}
        }
    }

    /// Every choice's picks must be among its options, or the host drops the whole panel.
    fn check_choices(v: &Value) -> Result<(), String> {
        match v {
            Value::Object(m) => {
                if let Some(Value::Object(val)) = m.get("kind").and_then(|k| k.get("value")) {
                    if let (Some(ids), Some(Value::Array(picks))) = (
                        val.get("ty").and_then(|t| t.get("choice")).and_then(|c| c.get("options")).and_then(Value::as_array),
                        val.get("value").and_then(|x| x.get("choice")),
                    ) {
                        let ids: Vec<&str> = ids.iter().filter_map(|o| o.get("id").and_then(Value::as_str)).collect();
                        if let Some(bad) = picks.iter().filter_map(Value::as_str).find(|p| !ids.contains(p)) {
                            return Err(format!("{} picks `{bad}`, which is no option", m.get("id").and_then(Value::as_str).unwrap_or("?")));
                        }
                    }
                }
                m.values().try_for_each(check_choices)
            }
            Value::Array(a) => a.iter().try_for_each(check_choices),
            _ => Ok(()),
        }
    }

    /// The host drops a panel whose tree fails `check_tree` (a duplicate node id left the Study
    /// panel blank in the real app), so every study's tree and every item's properties must pass.
    #[test]
    fn the_trees_and_properties_pass_the_hosts_tree_check() {
        use craft_addin::craft_channel::ui::check_tree;
        let mut fc = FieldCraft::new();
        fc.bodies = vec![bar()];
        fc.parameters = vec![parameter("arm_t")];
        fc.goals_ok = true;
        for analysis in [Analysis::Stress, Analysis::Flow, Analysis::Duct] {
            fc.analysis = analysis;
            check_tree(TREE, &fc.tree()).unwrap_or_else(|e| panic!("tree of study {:?}: {e}", fc.analysis.kind()));
            let mut ids = Vec::new();
            collect_ids(&fc.tree(), &mut ids);
            let mut sorted = ids.clone();
            sorted.sort();
            sorted.dedup();
            let mut dups = ids.clone();
            for id in &sorted { if let Some(i) = dups.iter().position(|d| d == id) { dups.remove(i); } }
            assert!(dups.is_empty(), "duplicate node ids in the tree of study {:?}: {dups:?}", fc.analysis.kind());
            for (item, key) in Item::ALL {
                fc.selected = item;
                check_tree(PROPS, &fc.properties()).unwrap_or_else(|e| panic!("{key} properties of study {:?}: {e}", fc.analysis.kind()));
                check_choices(&fc.properties()).unwrap_or_else(|e| panic!("{key} properties: {e}"));
                let mut ids = Vec::new();
                collect_ids(&fc.properties(), &mut ids);
                let mut seen = std::collections::HashSet::new();
                let dups: Vec<_> = ids.iter().filter(|i| !seen.insert((*i).clone())).collect();
                assert!(dups.is_empty(), "duplicate node ids in {key} properties of study {:?}: {dups:?}", fc.analysis.kind());
            }
        }
    }

    #[test]
    fn commands_set_up_a_stress_study_from_the_selection() {
        let mut fc = FieldCraft::new();
        fc.bodies = vec![bar()];
        fc.selection = vec![FacePick { body: "Bar".into(), face: 0 }];
        fc.use_selection(Item::Fixed).unwrap();
        assert_eq!((fc.stress.fixed.clone(), fc.selected), (names(&["F0"]), Item::Fixed));
        fc.selection = vec![];
        fc.use_selection(Item::Load).unwrap();
        assert!(fc.problem.as_deref().unwrap().contains("Select one or more faces of Bar"));
        let tree = serde_json::to_string(&fc.tree()).unwrap();
        assert!(tree.contains("Fixed: 1 face") && tree.contains("▸ Force"), "{tree}");
    }

    fn solved_flow() -> flow::Solved {
        flow::Solved {
            pressure: vec![],
            speed: vec![],
            drag: 0.0,
            drag_scale: 1.0,
            max_velocity: 0.0,
            clamped: false,
            fixed: flow::Fixed { dx: 0.1, min: [0.0; 3], max: [1.0; 3] },
            cells: 0,
            steps: 0,
            backend: "test".into(),
            reynolds: 0.0,
            warnings: vec![],
            seconds: 0.0,
            kept: streamlines::tests::uniform(),
        }
    }

    #[test]
    fn a_flow_result_offers_streamlines_and_sends_a_valid_overlay() {
        let mut fc = FieldCraft::new();
        fc.outcome = Some(("Pod".into(), 3, Outcome::Flow(solved_flow())));
        // Without overlay@0 negotiated: a note, no rows, no set.
        let mut rows = Vec::new();
        fc.result_rows(&mut rows);
        let text = serde_json::to_string(&rows).unwrap();
        assert!(text.contains("need a host with overlay") && !text.contains("streams_count"), "{text}");
        assert!(fc.streamline_set().is_none());
        fc.overlay = true;
        let mut rows = Vec::new();
        fc.result_rows(&mut rows);
        let text = serde_json::to_string(&rows).unwrap();
        for id in ["streams_show", "streams_count", "streams_seed", "streams_colour", "streams_trace"] {
            assert!(text.contains(id), "{id}");
        }
        let set = fc.streamline_set().unwrap().unwrap();
        assert_eq!((set.body.as_str(), set.revision), ("Pod", 3));
        assert_eq!(set.check(), Ok(()));
        // Off: nothing to send.
        fc.streams.show = false;
        assert!(fc.streamline_set().is_none());
    }

    #[test]
    fn streamlines_start_from_a_picked_point_or_face_and_vectors_follow_the_result() {
        let mut fc = FieldCraft::new();
        fc.overlay = true;
        fc.outcome = Some(("Pod".into(), 3, Outcome::Flow(solved_flow())));
        // Picked point with nothing picked: the trace says what to do.
        fc.streams.seed = streamlines::Seed::Point;
        assert!(fc.streamline_set().unwrap().unwrap_err().contains("pick a face or a point"));
        // A point on the upstream face of the block (x = 50 mm), normal -x: the stream is +x,
        // so seeds go along +normal (outside) = upstream of the face, and then flow downstream.
        fc.picked = vec![PointPick { body: "Pod".into(), face: Some(0), position: [50.0, 32.5, 32.5], normal: [-1.0, 0.0, 0.0] }];
        let set = fc.streamline_set().unwrap().unwrap();
        assert_eq!(set.check(), Ok(()));
        let first = set.lines[0].points[0];
        assert!(first < 50.0 && first > 40.0, "{first}");
        // Vectors: off by default, on gives a glyph set with its own id.
        assert!(fc.vector_set().is_none());
        fc.vectors.show = true;
        let v = fc.vector_set().unwrap().unwrap();
        assert_eq!((v.id.as_str(), v.glyphs.len()), ("vectors", 1));
        let mut rows = Vec::new();
        fc.result_rows(&mut rows);
        let text = serde_json::to_string(&rows).unwrap();
        for id in ["vectors_show", "vectors_density", "streams_seed_n"] {
            assert!(text.contains(id), "{id}");
        }
    }

    #[test]
    fn supports_follow_face_names_when_faces_are_renumbered() {
        let body = bar();
        let flipped = renumbered(&body);
        let study = cantilever();
        assert_eq!((stress::resolve(&body, &study.fixed).unwrap(), stress::resolve(&body, &study.loaded).unwrap()), (vec![0], vec![1]));
        assert_eq!((stress::resolve(&flipped, &study.fixed).unwrap(), stress::resolve(&flipped, &study.loaded).unwrap()), (vec![5], vec![4]));
        let r = stress::solve(&flipped, &study, &|| false, &mut |_, _| {}).unwrap();
        let tip = r.peak_displacement.unwrap();
        assert!((tip - 1.0).abs() < 0.08, "the renumbered bar still bends as the bar: {tip} mm");
    }

    #[test]
    fn a_missing_face_is_refused_by_name_and_old_indices_convert() {
        let mut body = bar();
        body.faces[0].name = "G0".into();
        let f = stress::solve(&body, &cantilever(), &|| false, &mut |_, _| {}).err().unwrap();
        assert_eq!(f.code().as_str(), "fieldcraft.stress.face_missing");
        assert!(f.message().contains("F0"), "{}", f.message());
        // A study from before names stored indices: converted on load to the names of that body.
        assert_eq!(stress::names_of(&bar(), &[0, 1]), names(&["F0", "F1"]));
        let mut unnamed = bar();
        unnamed.faces[2].name.clear();
        assert_eq!(stress::names_of(&unnamed, &[2]), names(&["f2"]));
        assert_eq!(stress::resolve(&unnamed, &names(&["f2"])).unwrap(), vec![2]);
    }

    #[test]
    fn a_solve_stops_when_cancelled_between_stages_or_inside() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let body = bar();
        let r = stress::solve(&body, &cantilever(), &|| true, &mut |_, _| {});
        assert!(matches!(r, Err(Failure::Stopped { .. })));
        let flag = AtomicBool::new(false);
        let study = stress::Study { fineness: 2, ..cantilever() };
        let r = stress::solve(&body, &study, &|| flag.load(Ordering::Relaxed), &mut |f, _| {
            if f >= 0.15 {
                flag.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(r, Err(Failure::Stopped { .. })), "stopped mid-solve");
    }

    #[test]
    fn a_plan_is_refused_with_what_to_fix() {
        let ok = goal_study();
        assert!(plan_for(&ok).is_ok());
        let code = |r: Result<goalmsg::Plan, Failure>| r.err().unwrap().code().as_str().to_owned();
        assert_eq!(code(plan_for(&goals::Study { parameter: None, ..goal_study() })), "fieldcraft.goals.no_parameter");
        assert_eq!(code(plan_for(&goals::Study { parameter: Some("nope".into()), ..goal_study() })), "fieldcraft.goals.parameter_missing");
        assert_eq!(code(plan_for(&goals::Study { from: 5.0, to: 5.0, ..goal_study() })), "fieldcraft.goals.range");
        assert_eq!(code(plan_for(&goals::Study { mode: goals::ModeKind::Seek, lo: 9.0, hi: 3.0, ..goal_study() })), "fieldcraft.goals.range");
        assert_eq!(code(plan_for(&goals::Study { steps: 26, ..goal_study() })), "fieldcraft.goals.steps");
        assert_eq!(code(plan_for(&goals::Study { target: f64::NAN, ..goal_study() })), "fieldcraft.goals.target");
        let (flow_study, params) = (flow::Study::default(), [parameter("arm_t")]);
        let no_supports = stress::Study { fixed: vec![], ..cantilever() };
        let studies = goals::Studies { stress: &no_supports, flow: &flow_study, duct: no_duct() };
        assert_eq!(code(goals::plan("g", goals::Kind::Stress, &studies, &ok, &params, Some(&bar()))), "fieldcraft.stress.no_support");
        let studies = goals::Studies { stress: &cantilever_study(), flow: &flow_study, duct: no_duct() };
        assert_eq!(code(goals::plan("g", goals::Kind::Stress, &studies, &ok, &params, None)), "fieldcraft.no_body");
        // A stress goal on an airflow study (and the reverse) is refused with the way out.
        assert_eq!(code(goals::plan("g", goals::Kind::Flow, &studies, &ok, &params, Some(&bar()))), "fieldcraft.goals.output_analysis");
        let flow_goal = goals::Study { output: 3, ..goal_study() };
        assert_eq!(code(goals::plan("g", goals::Kind::Stress, &studies, &flow_goal, &params, Some(&bar()))), "fieldcraft.goals.output_analysis");
        let seek = plan_for(&goals::Study { mode: goals::ModeKind::Seek, ..goal_study() }).unwrap();
        assert!(matches!(seek.mode, goalmsg::Mode::Seek(ref s) if s.goal == goals::GOAL_ID));
    }

    #[test]
    fn goals_evaluate_solves_the_requests_bodies_and_leaves_the_users_result_alone() {
        let mut fc = FieldCraft::new();
        fc.bodies = vec![bar()];
        fc.stress = cantilever();
        fc.parameters = vec![parameter("arm_t")];
        fc.goal_study = goal_study();
        let users = stress::solve(&bar(), &fc.stress, &|| false, &mut |_, _| {}).unwrap();
        let users_peak = users.peak_stress.clone().unwrap().0;
        fc.outcome = Some(("Bar".into(), 1, Outcome::Stress(users)));
        let plan = fc.goals_plan(json!({"run": "g-1"})).unwrap();
        assert_eq!(plan["parameter"], "arm_t");
        let plan: goalmsg::Plan = serde_json::from_value(plan).unwrap();
        // A thinner bar from the host's rebuild: stress is higher, the order of beam theory (300 MPa at 10 mm).
        let thin = goals::evaluate(&evaluate_request(vec![bar_sized(8.0)]), &plan, "Bar", &studies(&fc.stress), &mut None, &|| false, &mut |_, _| {})
            .unwrap();
        assert!(thin.ok, "{thin:?}");
        let thin_stress = thin.values["g1"];
        assert!(thin_stress > 200.0 && thin_stress < 1500.0, "{thin_stress} MPa");
        let normal =
            goals::evaluate(&evaluate_request(vec![bar()]), &plan, "Bar", &studies(&fc.stress), &mut None, &|| false, &mut |_, _| {}).unwrap();
        assert!(normal.values["g1"] > 200.0 && normal.values["g1"] < 900.0, "{:?}", normal.values);
        assert!(thin_stress > normal.values["g1"] * 1.2, "a thinner arm is more stressed: {thin_stress} vs {}", normal.values["g1"]);
        // The add-in's own state is what it was: the same body list and the same result.
        assert_eq!(fc.bodies.len(), 1);
        assert_eq!(fc.bodies[0], bar());
        let Some((_, 1, Outcome::Stress(kept))) = &fc.outcome else { panic!("the user's result is gone") };
        assert_eq!(kept.peak_stress.as_ref().unwrap().0, users_peak);
        // Mass is the volume times the density: 100 x 20 x 10 mm of steel is 0.157 kg.
        let mass_plan = goalmsg::Plan { goals: vec![goalmsg::Goal { output: goalmsg::Output::Mass, ..plan.goals[0].clone() }], ..plan.clone() };
        let m =
            goals::evaluate(&evaluate_request(vec![bar()]), &mass_plan, "Bar", &studies(&fc.stress), &mut None, &|| false, &mut |_, _| {}).unwrap();
        assert!((m.values["g1"] - 0.157).abs() < 0.157 * 0.06, "{:?}", m.values);
    }

    #[test]
    fn goals_evaluate_fails_a_point_or_stops_but_never_guesses() {
        let plan = plan_for(&goal_study()).unwrap();
        let study = cantilever();
        let go = |bodies: Vec<Body>, run: &str, cancel: bool| {
            let req = goalmsg::Evaluate { run: run.into(), ..evaluate_request(bodies) };
            goals::evaluate(&req, &plan, "Bar", &studies(&study), &mut None, &move || cancel, &mut |_, _| {})
        };
        let mut gone = bar();
        gone.faces[0].name = "G0".into();
        let r = go(vec![gone], "g-1", false).unwrap();
        assert!(!r.ok && r.failure.as_ref().unwrap().code == "fieldcraft.stress.face_missing", "{r:?}");
        let mut other = bar();
        other.name = "Other".into();
        let r = go(vec![other], "g-1", false).unwrap();
        assert_eq!(r.failure.unwrap().code, "fieldcraft.goals.body_missing");
        assert!(go(vec![], "g-1", false).is_err());
        assert_eq!(go(vec![bar()], "g-2", false).err().unwrap().code().as_str(), "fieldcraft.goals.no_plan");
        assert!(matches!(go(vec![bar()], "g-1", true), Err(Failure::Stopped { .. })));
    }

    #[test]
    fn the_goals_step_is_in_the_tree_and_its_rows_use_existing_nodes() {
        let mut fc = FieldCraft::new();
        fc.bodies = vec![bar()];
        fc.parameters = vec![parameter("arm_t")];
        let mut rows = Vec::new();
        fc.goal_rows(&mut rows);
        assert!(serde_json::to_string(&rows).unwrap().contains("need a host with goals"));
        fc.goals_ok = true;
        fc.goal_study.parameter = Some("arm_t".into());
        let mut rows = Vec::new();
        fc.goal_rows(&mut rows);
        let text = serde_json::to_string(&rows).unwrap();
        for id in ["goal_param", "goal_mode", "goal_from", "goal_output", "goal_rel", "goal_target"] {
            assert!(text.contains(id), "{id}");
        }
        assert!(
            serde_json::to_string(&fc.tree()).unwrap().contains("Max von Mises stress &lt; 100")
                || serde_json::to_string(&fc.tree()).unwrap().contains("Max von Mises stress < 100")
        );
        // A reported table shows as readouts, with the best.
        fc.run.plan = Some(plan_for(&goal_study()).unwrap());
        for i in 0..3 {
            let values = std::collections::BTreeMap::from([("g1".to_owned(), 90.0 + f64::from(i))]);
            fc.run.points.push(goalmsg::Point {
                run: "g-1".into(),
                index: i,
                value: 4.0 + f64::from(i),
                values,
                status: goalmsg::PointStatus::Ok,
                step: None,
                message: None,
            });
        }
        fc.run.end = Some(goalmsg::End {
            run: "g-1".into(),
            status: goalmsg::EndStatus::Done,
            reason: goalmsg::StopReason::Tolerance,
            best: Some(goalmsg::Best { index: 1, value: 5.0, values: Default::default() }),
            message: None,
        });
        let mut rows = Vec::new();
        fc.goal_rows(&mut rows);
        let text = serde_json::to_string(&rows).unwrap();
        assert!(text.contains("run2") && text.contains("run_best") && text.contains("run_end"), "{text}");
    }

    #[test]
    fn a_flow_plan_fixes_the_grid_and_refuses_what_it_cannot_measure() {
        let (stress, flow_study) = (cantilever(), flow::Study::default());
        let studies = goals::Studies { stress: &stress, flow: &flow_study, duct: no_duct() };
        let params = [parameter("arm_t")];
        let cube = block(10.0, 10.0, 10.0);
        let max_speed = goals::Study { output: 3, ..goal_study() };
        let drag = goals::Study { output: 4, ..goal_study() };
        let code = |r: Result<goalmsg::Plan, Failure>| r.err().unwrap().code().as_str().to_owned();
        let plan = goals::plan("g", goals::Kind::Flow, &studies, &max_speed, &params, Some(&cube)).unwrap();
        // 32 cells across a 10 mm body at the normal grid.
        assert_eq!(plan.analysis, goalmsg::Analysis::Flow);
        assert!((plan.cell_mm.unwrap() - 10.0 / 32.0).abs() < 1e-9, "{:?}", plan.cell_mm);
        // A seek cannot narrow below a cell (the host clamps its tolerance to it).
        let seek = goals::Study { mode: goals::ModeKind::Seek, ..max_speed.clone() };
        let plan = goals::plan("g", goals::Kind::Flow, &studies, &seek, &params, Some(&cube)).unwrap();
        assert!(matches!(plan.mode, goalmsg::Mode::Seek(ref s) if (s.parameter_tol.unwrap() - 10.0 / 32.0).abs() < 1e-9));
        // A sweep whose steps are below a cell would not tell neighbours apart.
        let fine = goals::Study { from: 4.0, to: 4.2, steps: 5, ..max_speed.clone() };
        assert_eq!(code(goals::plan("g", goals::Kind::Flow, &studies, &fine, &params, Some(&cube))), "fieldcraft.goals.step_below_cell");
        // Pressure drop and mass flow are the duct's: an airflow study refuses them.
        for output in [5, 6] {
            let duct = goals::Study { output, ..max_speed.clone() };
            let f = goals::plan("g", goals::Kind::Flow, &studies, &duct, &params, Some(&cube)).err().unwrap();
            assert_eq!(f.code().as_str(), "fieldcraft.goals.output_analysis");
            assert!(f.message().contains("airflow"));
        }
        // Drag is refused where the grid cannot resolve air (the solver says "drag is not indicative").
        let fast = flow::Study { speed: 100.0, ..flow::Study::default() };
        let big = block(100.0, 100.0, 100.0);
        let studies = goals::Studies { stress: &stress, flow: &fast, duct: no_duct() };
        assert_eq!(code(goals::plan("g", goals::Kind::Flow, &studies, &drag, &params, Some(&big))), "fieldcraft.goals.drag_not_indicative");
        let two_points = goals::Study { steps: 2, ..max_speed.clone() };
        assert!(goals::plan("g", goals::Kind::Flow, &studies, &two_points, &params, Some(&big)).is_ok(), "max speed is still fine there");
        assert!(flow::lattice(100.0, 0.1, 0.1 / 24.0).clamped && !flow::lattice(10.0, 0.01, 0.01 / 32.0).clamped);
    }

    /// A plate square to the flow must show positive pressure drag: a sign or direction slip in the
    /// pressure integral would turn it negative.
    #[test]
    fn a_plate_square_to_the_flow_has_positive_pressure_drag() {
        let body = block(10.0, 40.0, 40.0);
        let r = flow::solve(&body, &cpu_flow(), &|| false, &mut |_, _| {}).unwrap();
        assert!(r.drag > 0.0, "drag {} N", r.drag);
        assert!(r.drag_text().ends_with(" N") && !r.drag_text().contains('≈'), "a real drag is shown as a number: {}", r.drag_text());
        let quiet = flow::Solved { drag: -0.01 * r.drag_scale, ..r };
        assert_eq!(quiet.drag_text(), "≈ 0 N (below resolution)");
    }

    #[test]
    fn the_flow_goes_the_same_way_twice_on_the_cpu_scheme() {
        let body = block(10.0, 10.0, 10.0);
        let run = |progress: &mut dyn FnMut(f64, &str)| flow::solve(&body, &cpu_flow(), &|| false, progress).unwrap();
        let (a, b) = (run(&mut |_, _| {}), run(&mut |_, _| {}));
        assert_eq!((a.drag, a.max_velocity), (b.drag, b.max_velocity), "same value twice, same number");
        assert!(a.max_velocity.is_finite() && a.max_velocity > 5.0 && a.max_velocity < 40.0, "{} m/s", a.max_velocity);
        assert!(a.drag.is_finite());
        assert!((a.fixed.dx - 0.003).abs() < 1e-12);
        assert_eq!(
            a.kept.grid.cells,
            [(a.fixed.max[0] - a.fixed.min[0]).div_euclid(0.003).round() as usize, a.kept.grid.cells[1], a.kept.grid.cells[2]]
        );
    }

    #[test]
    fn a_flow_run_keeps_its_grid_and_never_touches_the_users_result() {
        let plan = flow_plan(goalmsg::Output::MaxVelocity);
        let flow_study = cpu_flow();
        let stress = cantilever();
        let studies = goals::Studies { stress: &stress, flow: &flow_study, duct: no_duct() };
        let mut grid = None;
        let go = |body: Body, grid: &mut Option<flow::Fixed>, cancel: bool| {
            let req = goalmsg::Evaluate { bodies: vec![body], ..evaluate_request(vec![]) };
            goals::evaluate(&req, &plan, "Bar", &studies, grid, &move || cancel, &mut |_, _| {})
        };
        let named = |lx, ly, lz| Body { name: "Bar".into(), ..block(lx, ly, lz) };
        let first = go(named(10.0, 10.0, 10.0), &mut grid, false).unwrap();
        assert!(first.ok, "{first:?}");
        let fixed = grid.clone().expect("the first point fixes the grid");
        assert!((fixed.dx - 0.003).abs() < 1e-12, "the plan's cell_mm is the grid's spacing");
        // The same value again on the fixed grid: the same number.
        let again = go(named(10.0, 10.0, 10.0), &mut grid, false).unwrap();
        assert_eq!(first.values, again.values);
        assert_eq!(grid, Some(fixed.clone()), "later points reuse the grid");
        // A slightly bigger body: same grid, a different number.
        let wider = go(named(10.0, 14.0, 10.0), &mut grid, false).unwrap();
        assert!(wider.ok && grid == Some(fixed.clone()));
        // A body that outgrows the box is a failed point with the reason, not a wrong number.
        let huge = go(named(10.0, 10.0, 80.0), &mut grid, false).unwrap();
        assert!(!huge.ok && huge.failure.unwrap().code == "fieldcraft.flow.outgrew");
        // Drag on the CPU grid at 10 m/s is indicative, so it is a number.
        let drag_plan = flow_plan(goalmsg::Output::Drag);
        let req = goalmsg::Evaluate { bodies: vec![named(10.0, 10.0, 10.0)], ..evaluate_request(vec![]) };
        let d = goals::evaluate(&req, &drag_plan, "Bar", &studies, &mut grid, &|| false, &mut |_, _| {}).unwrap();
        assert!(d.ok && d.values["g1"].is_finite(), "{d:?}");
        // Stop: the existing cancel works between LBM chunks.
        assert!(matches!(go(named(10.0, 10.0, 10.0), &mut grid, true), Err(Failure::Stopped { .. })));
        // The user's own result is not in reach of an evaluation: a goals run leaves it as it was.
        let mut fc = FieldCraft::new();
        let r = stress::solve(&bar(), &cantilever(), &|| false, &mut |_, _| {}).unwrap();
        let before = r.peak_displacement;
        fc.outcome = Some(("Bar".into(), 1, Outcome::Stress(r)));
        let _ = go(named(10.0, 10.0, 10.0), &mut grid, false).unwrap();
        let Some((_, 1, Outcome::Stress(kept))) = &fc.outcome else { panic!() };
        assert_eq!(kept.peak_displacement, before);
    }

    /// A duct goals run on the CPU scheme: pressure drop and mass flow are values, the first point
    /// fixes a grid with room to grow, a wider pipe on it lowers the drop, a gone face is a failed
    /// point, and an airflow study refuses a duct goal at the plan.
    #[test]
    fn a_duct_run_keeps_its_grid_and_a_wider_pipe_lowers_the_drop() {
        let code = |r: Result<goalmsg::Plan, Failure>| r.err().unwrap().code().as_str().to_owned();
        let pipe_d = |d: f64| Body { name: "Pipe".into(), ..duct::tests::pipe(d / 2.0, 40.0, 32) };
        let duct_study = duct::tests::study(0.00125, 0.03);
        let (stress, flow_study) = (cantilever(), cpu_flow());
        let studies = goals::Studies { stress: &stress, flow: &flow_study, duct: &duct_study };
        let params = [parameter("d")];
        let go_plan = |output: usize| {
            let g = goals::Study { parameter: Some("d".into()), output, from: 6.0, to: 10.0, steps: 2, ..goals::Study::default() };
            goals::plan("g-1", goals::Kind::Duct, &studies, &g, &params, Some(&pipe_d(8.0)))
        };
        let plan = go_plan(5).unwrap();
        assert_eq!(plan.analysis, goalmsg::Analysis::Flow);
        assert!(plan.cell_mm.is_some_and(|c| (c - 1.25).abs() < 0.05), "{:?}", plan.cell_mm);
        // A duct goal on an airflow plan, and a stress goal on a duct plan, are refused.
        let g = goals::Study { parameter: Some("d".into()), output: 5, ..goals::Study::default() };
        assert_eq!(code(goals::plan("g", goals::Kind::Flow, &studies, &g, &params, Some(&pipe_d(8.0)))), "fieldcraft.goals.output_analysis");
        let g = goals::Study { parameter: Some("d".into()), output: 0, ..goals::Study::default() };
        assert_eq!(code(goals::plan("g", goals::Kind::Duct, &studies, &g, &params, Some(&pipe_d(8.0)))), "fieldcraft.goals.output_analysis");
        // The duct needs its faces at the plan too.
        let none = duct::Study { inlet: vec![], ..duct_study.clone() };
        let bare = goals::Studies { stress: &stress, flow: &flow_study, duct: &none };
        let g = goals::Study { parameter: Some("d".into()), output: 5, ..goals::Study::default() };
        assert_eq!(code(goals::plan("g", goals::Kind::Duct, &bare, &g, &params, Some(&pipe_d(8.0)))), "fieldcraft.duct.no_inlet");
        let mut grid = None;
        let mut go = |plan: &goalmsg::Plan, body: Body, studies: &goals::Studies| {
            let req = goalmsg::Evaluate { run: plan.run.clone(), bodies: vec![body], ..evaluate_request(vec![]) };
            goals::evaluate(&req, plan, "Pipe", studies, &mut grid, &|| false, &mut |_, _| {}).unwrap()
        };
        let narrow = go(&plan, pipe_d(6.0), &studies);
        assert!(narrow.ok, "{narrow:?}");
        let wide = go(&plan, pipe_d(10.0), &studies);
        assert!(wide.ok, "a wider pipe fits the grid the first point left room in: {wide:?}");
        assert!(wide.values["g1"] > 0.0 && wide.values["g1"] < narrow.values["g1"], "{:?} against {:?}", wide.values, narrow.values);
        let flow_out = go(&go_plan(6).unwrap(), pipe_d(8.0), &studies);
        assert!(flow_out.ok && flow_out.values["g1"] > 0.0, "{flow_out:?}");
        // A gone face is a failed point with the reason.
        let gone = duct::Study { outlet: vec!["gone".into()], ..duct_study.clone() };
        let lost = goals::Studies { stress: &stress, flow: &flow_study, duct: &gone };
        let f = go(&plan, pipe_d(8.0), &lost);
        assert!(!f.ok && f.failure.unwrap().code == "fieldcraft.duct.face_missing");
    }

    #[test]
    fn the_cpu_flow_stops_between_chunks_when_asked() {
        let body = block(10.0, 10.0, 10.0);
        let seen = std::sync::atomic::AtomicBool::new(false);
        let r = flow::solve(&body, &cpu_flow(), &|| seen.load(std::sync::atomic::Ordering::Relaxed), &mut |f, _| {
            if f > 0.1 {
                seen.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        assert!(matches!(r, Err(Failure::Stopped { .. })));
    }

    #[test]
    fn the_bar_is_a_valid_body() {
        assert_eq!(bar().check(), Ok(()));
    }

    /// A steel cantilever, 100 mm long, 20 x 10 mm, fixed at x = 0, 1 kN down at the free end:
    /// beam theory gives a tip deflection F L³ / (3 E I) = 1.00 mm (shear adds about 1 %).
    #[test]
    fn the_cantilever_bends_as_beam_theory_says() {
        let body = bar();
        let study = cantilever();
        let r = stress::solve(&body, &study, &|| false, &mut |_, _| {}).unwrap();
        let tip = r.peak_displacement.unwrap();
        assert!((tip - 1.0).abs() < 0.08, "tip deflection {tip} mm");
        assert!((r.reaction[2] - 1000.0).abs() < 1.0, "{:?}", r.reaction);
        assert_eq!(r.von_mises.len(), body.position_count());
        let far_end = r.displacement.iter().zip(body.positions.as_chunks::<3>().0.iter()).filter(|(_, p)| p[0] == 100.0).filter_map(|(d, _)| *d);
        assert!(far_end.into_iter().all(|d| (f64::from(d) - tip).abs() < 0.05 * tip));
    }

    #[test]
    fn a_study_without_supports_or_loads_is_refused() {
        let body = bar();
        let mut study = stress::Study::default();
        assert!(stress::model(&body, &study).unwrap_err().message().contains("Nothing holds"));
        study.fixed = names(&["F0"]);
        assert!(stress::model(&body, &study).unwrap_err().message().contains("Nothing loads"));
        study.loaded = names(&["F0"]);
        assert!(stress::model(&body, &study).unwrap_err().message().contains("both fixed and loaded"));
        study.loaded = names(&["F1"]);
        study.force = [0.0; 3];
        assert!(stress::model(&body, &study).unwrap_err().message().contains("zero"));
        study.force = [0.0, 0.0, -100.0];
        assert!(stress::model(&body, &study).is_ok());
    }
}
