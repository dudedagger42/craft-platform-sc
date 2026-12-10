//! The Goals step: a parameter of the design swept or sought until a stress goal is met. The host
//! (SolidCraft) owns the design and the loop; this side validates the study (`goals.plan`) and
//! solves the trial bodies it is sent (`goals.evaluate`), and keeps the table the host reports
//! (`goals.point`, `goals.end`) for its Results rows.

use std::collections::BTreeMap;

use craft_addin::craft_channel::design::Body;
use craft_addin::craft_channel::goals::{
    Analysis, End, Evaluate, EvaluateResult, Failure as GoalFailure, Goal, MAX_POINTS, Mode, Output, Parameter, Plan, Point, PointStatus, Prefer,
    Relation, SeekSpec, Sweep,
};
use craft_addin::craft_channel::message::Failure;
use craft_addin::refuse;

use crate::duct;
use crate::flow;
use crate::stress;

/// The one goal of the study (the step offers one for now); a seek names it.
pub const GOAL_ID: &str = "g1";
/// Cross-section a duct run's first grid leaves to grow, each side, as a fraction of the duct's size.
const GROW: f64 = 0.5;
/// Rows of the table the Results panel lists.
pub const MAX_ROWS: usize = MAX_POINTS;

/// What a goal output needs.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Stress,
    Flow,
    /// A duct study: the pressure drop and the mass flow through it.
    Duct,
}

pub const OUTPUTS: [(&str, &str, Output, &str, Kind); 7] = [
    ("max_von_mises", "Max von Mises stress", Output::MaxVonMises, "MPa", Kind::Stress),
    ("max_displacement", "Max displacement", Output::MaxDisplacement, "mm", Kind::Stress),
    ("mass", "Mass", Output::Mass, "kg", Kind::Stress),
    ("max_velocity", "Max air speed", Output::MaxVelocity, "m/s", Kind::Flow),
    ("drag", "Pressure drag", Output::Drag, "N", Kind::Flow),
    ("pressure_drop", "Pressure drop (duct)", Output::PressureDrop, "Pa", Kind::Duct),
    ("mass_flow", "Mass flow (duct)", Output::MassFlow, "kg/s", Kind::Duct),
];

/// A label short enough for a segmented control in the narrow Properties panel.
pub fn short_label<'a>(id: &str, full: &'a str) -> &'a str {
    match id {
        "max_von_mises" => "Stress",
        "max_displacement" => "Displacement",
        "max_velocity" => "Air speed",
        "drag" => "Drag",
        "pressure_drop" => "Pressure drop",
        "mass_flow" => "Mass flow",
        _ => full,
    }
}

/// The indices into [`OUTPUTS`] the Goals step offers for a study kind.
pub fn outputs_for(kind: Kind) -> Vec<usize> {
    (0..OUTPUTS.len()).filter(|&i| OUTPUTS.get(i).is_some_and(|o| o.4 == kind)).collect()
}

/// The studies a goal can be evaluated on.
pub struct Studies<'a> {
    pub stress: &'a stress::Study,
    pub flow: &'a flow::Study,
    pub duct: &'a duct::Study,
}

pub const RELATIONS: [(&str, &str, Relation); 3] =
    [("<", "less than", Relation::Less), (">", "greater than", Relation::Greater), ("=", "equal to", Relation::Equal)];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ModeKind {
    Sweep,
    Seek,
}

/// What the Goals step holds.
#[derive(Clone, Debug)]
pub struct Study {
    pub parameter: Option<String>,
    pub mode: ModeKind,
    pub from: f64,
    pub to: f64,
    pub steps: u32,
    pub lo: f64,
    pub hi: f64,
    pub prefer: Prefer,
    pub output: usize,
    pub relation: usize,
    pub target: f64,
}

impl Default for Study {
    fn default() -> Self {
        Study {
            parameter: None,
            mode: ModeKind::Sweep,
            from: 4.0,
            to: 12.0,
            steps: 5,
            lo: 4.0,
            hi: 20.0,
            prefer: Prefer::Min,
            output: 0,
            relation: 0,
            target: 100.0,
        }
    }
}

impl Study {
    pub fn unit(&self) -> &'static str {
        OUTPUTS.get(self.output).map_or("", |o| o.3)
    }

    /// One line for the study tree.
    pub fn summary(&self) -> String {
        let out = OUTPUTS.get(self.output).map_or("", |o| o.1);
        let rel = RELATIONS.get(self.relation).map_or("<", |r| r.0);
        let by = self.parameter.as_deref().unwrap_or("no parameter");
        let how = match self.mode {
            ModeKind::Sweep => format!("sweep {} to {}", self.from, self.to),
            ModeKind::Seek => format!("seek {} to {}", self.lo, self.hi),
        };
        format!("{out} {rel} {} {} by {by} ({how})", self.target, self.unit())
    }
}

/// The table the host reports while it runs.
#[derive(Clone, Debug, Default)]
pub struct Run {
    pub plan: Option<Plan>,
    pub points: Vec<Point>,
    pub end: Option<End>,
    /// A flow or duct run's grid, fixed at its first solved point.
    pub grid: Option<flow::Fixed>,
}

fn goal_of(study: &Study) -> Result<Goal, Failure> {
    let (_, _, output, unit, _) =
        OUTPUTS.get(study.output).ok_or_else(|| refuse("fieldcraft.goals.output", "Choose what the goal measures.", "goal"))?;
    let (_, _, relation) =
        RELATIONS.get(study.relation).ok_or_else(|| refuse("fieldcraft.goals.relation", "Choose less than, greater than or equal to.", "goal"))?;
    if !study.target.is_finite() {
        return Err(refuse("fieldcraft.goals.target", "The goal's target is not a number.", "target"));
    }
    Ok(Goal {
        id: GOAL_ID.into(),
        output: *output,
        relation: *relation,
        target: study.target,
        unit: (*unit).into(),
        tolerance_pct: None,
        abs_tolerance: None,
    })
}

fn kind_check(goals: &Study, want: Kind) -> Result<(), Failure> {
    match OUTPUTS.get(goals.output).map(|o| o.4) {
        Some(k) if k != want => Err(refuse(
            "fieldcraft.goals.output_analysis",
            match want {
                Kind::Stress => "That goal measures an airflow or duct study: choose a stress output.",
                Kind::Flow => "That goal does not measure an airflow study: choose max air speed or pressure drag.",
                Kind::Duct => "That goal does not measure a duct study: choose pressure drop or mass flow.",
            },
            "goal",
        )),
        _ => Ok(()),
    }
}

/// Validates the study and returns the plan the host runs: a stress study with supports and
/// loads on the body, or an airflow study; a parameter the host listed, a goal this study can
/// measure, and a sane range. A refusal says what to fix. A flow plan carries the cell spacing
/// the whole run uses.
pub fn plan(run: &str, kind: Kind, studies: &Studies, goals: &Study, parameters: &[Parameter], body: Option<&Body>) -> Result<Plan, Failure> {
    let body = body.ok_or_else(|| refuse("fieldcraft.no_body", "The design has no closed solid body to check.", "body"))?;
    kind_check(goals, kind)?;
    let cell_mm = if kind == Kind::Duct {
        Some(duct::preview(body, studies.duct)?)
    } else if kind == Kind::Flow {
        let p = flow::preview(body, studies.flow)?;
        if OUTPUTS.get(goals.output).is_some_and(|o| o.2 == Output::Drag) && p.clamped {
            return Err(refuse(
                "fieldcraft.goals.drag_not_indicative",
                "At this air speed and size the grid cannot resolve air, so drag is not indicative: lower the speed, choose the fine grid, or goal on max air speed.",
                "goal",
            ));
        }
        Some(p.cell_mm)
    } else {
        // Supports, loads, the force and the material are checked as a solve would.
        stress::model(body, studies.stress)?;
        None
    };
    let name = goals.parameter.as_deref().ok_or_else(|| refuse("fieldcraft.goals.no_parameter", "Choose the parameter to change.", "parameter"))?;
    let parameter = parameters.iter().find(|p| p.name == name).ok_or_else(|| {
        refuse(
            "fieldcraft.goals.parameter_missing",
            &format!("The design has no parameter {name} (it may have been renamed or deleted): choose another."),
            "parameter",
        )
    })?;
    let goal = goal_of(goals)?;
    // A length changing by less than a cell is below what the fixed grid can tell apart.
    let cell_in_unit = cell_mm.filter(|_| parameter.unit == "mm");
    let mode = match goals.mode {
        ModeKind::Sweep => {
            if !goals.from.is_finite() || !goals.to.is_finite() || goals.from == goals.to {
                return Err(refuse("fieldcraft.goals.range", "The sweep needs two different numbers to go between.", "range"));
            }
            if goals.steps == 0 || goals.steps as usize > MAX_POINTS {
                return Err(refuse("fieldcraft.goals.steps", &format!("A sweep has 1 to {MAX_POINTS} points."), "steps"));
            }
            if let Some(cell) = cell_in_unit.filter(|_| goals.steps > 1) {
                let step = (goals.to - goals.from).abs() / f64::from(goals.steps - 1);
                if step < cell {
                    return Err(refuse(
                        "fieldcraft.goals.step_below_cell",
                        &format!(
                            "The sweep steps {step:.3} mm but the flow grid is {cell:.3} mm: neighbouring points would look the same. Use fewer points or a wider range."
                        ),
                        "steps",
                    ));
                }
            }
            Mode::Sweep(Sweep { from: goals.from, to: goals.to, steps: goals.steps })
        }
        ModeKind::Seek => {
            if !goals.lo.is_finite() || !goals.hi.is_finite() || goals.lo >= goals.hi {
                return Err(refuse("fieldcraft.goals.range", "The seek needs a low value below its high value.", "range"));
            }
            Mode::Seek(SeekSpec {
                goal: GOAL_ID.into(),
                lo: goals.lo,
                hi: goals.hi,
                prefer: Some(goals.prefer),
                max_evals: None,
                tolerance_pct: None,
                abs_tolerance: None,
                // A flow goal is a step function of the voxelisation: no use narrowing below a cell.
                parameter_tol: cell_in_unit,
            })
        }
    };
    let analysis = if kind == Kind::Stress { Analysis::Stress } else { Analysis::Flow };
    let plan = Plan { run: run.into(), analysis, parameter: parameter.name.clone(), unit: parameter.unit.clone(), mode, cell_mm, goals: vec![goal] };
    plan.check().map_err(|e| refuse("fieldcraft.goals.plan", &e, "study"))?;
    Ok(plan)
}

fn failed(code: &str, message: &str) -> EvaluateResult {
    EvaluateResult {
        ok: false,
        values: BTreeMap::new(),
        seconds: 0.0,
        warnings: vec![],
        failure: Some(GoalFailure { code: code.into(), message: message.into() }),
    }
}

/// Solves exactly the bodies of `request` for the planned goals. It reads the studies and nothing
/// else: the add-in's own bodies and its result are never touched (the one thing it writes is
/// the run's fixed flow grid, kept for the next point). A solve that refuses (a face gone, a body
/// missing, a body outgrowing the grid) is a failed point, not an error; a stop is an error.
pub fn evaluate(
    request: &Evaluate,
    plan: &Plan,
    study_body: &str,
    studies: &Studies,
    run_grid: &mut Option<flow::Fixed>,
    cancelled: &(dyn Fn() -> bool + Sync),
    progress: &mut dyn FnMut(f64, &str),
) -> Result<EvaluateResult, Failure> {
    if request.run != plan.run {
        return Err(refuse("fieldcraft.goals.no_plan", "That run was not planned here: plan it first.", "run"));
    }
    request.check().map_err(|e| refuse("fieldcraft.goals.bodies", &e, "bodies"))?;
    let Some(body) = request.bodies.iter().find(|b| b.name == study_body) else {
        return Ok(failed("fieldcraft.goals.body_missing", &format!("The trial design has no body {study_body}.")));
    };
    let outputs: Vec<(&Goal, Kind)> =
        plan.goals.iter().map(|g| (g, OUTPUTS.iter().find(|o| o.2 == g.output).map_or(Kind::Stress, |o| o.4))).collect();
    let kind = outputs.first().map_or(Kind::Stress, |o| o.1);
    if outputs.iter().any(|(_, k)| *k != kind) {
        return Err(refuse("fieldcraft.goals.output_analysis", "The goals of one run must all measure the same kind of study.", "goal"));
    }
    let mut values = BTreeMap::new();
    let (seconds, warnings) = if kind == Kind::Duct {
        let mut study = studies.duct.clone();
        // The first point leaves room for the widest the run goes; later points reuse its grid.
        study.room = if run_grid.is_none() { GROW } else { 0.0 };
        study.fixed = run_grid.clone();
        study.cell = plan.cell_mm.map(fieldcraft_model::units::geometry_length);
        let solved = match duct::solve(body, &study, cancelled, progress) {
            Ok(s) => s,
            Err(f) if matches!(f, Failure::Stopped { .. }) => return Err(f),
            Err(f) => return Ok(failed(f.code().as_str(), f.message())),
        };
        if run_grid.is_none() {
            *run_grid = Some(solved.fixed.clone());
        }
        for (g, _) in &outputs {
            let v = match g.output {
                Output::PressureDrop => solved.pressure_drop,
                Output::MassFlow => solved.mass_flow,
                _ => return Ok(failed("fieldcraft.goals.output_analysis", "That goal does not measure a duct study.")),
            };
            values.insert(g.id.clone(), v);
        }
        (solved.seconds, solved.warnings)
    } else if kind == Kind::Flow {
        let mut study = studies.flow.clone();
        study.fixed = run_grid.clone();
        study.cell = plan.cell_mm.map(fieldcraft_model::units::geometry_length);
        let solved = match flow::solve(body, &study, cancelled, progress) {
            Ok(s) => s,
            Err(f) if matches!(f, Failure::Stopped { .. }) => return Err(f),
            Err(f) => return Ok(failed(f.code().as_str(), f.message())),
        };
        if run_grid.is_none() {
            *run_grid = Some(solved.fixed.clone());
        }
        for (g, _) in &outputs {
            let v = match g.output {
                Output::MaxVelocity => solved.max_velocity,
                Output::Drag if solved.clamped => {
                    return Ok(failed(
                        "fieldcraft.goals.drag_not_indicative",
                        "The grid could not resolve air at this speed, so drag is not indicative.",
                    ));
                }
                Output::Drag => solved.drag,
                _ => return Ok(failed("fieldcraft.goals.output_analysis", "That goal does not measure an airflow study.")),
            };
            values.insert(g.id.clone(), v);
        }
        (solved.seconds, solved.warnings)
    } else {
        let solved = match stress::solve(body, studies.stress, cancelled, progress) {
            Ok(s) => s,
            Err(f) if matches!(f, Failure::Stopped { .. }) => return Err(f),
            Err(f) => return Ok(failed(f.code().as_str(), f.message())),
        };
        for (g, _) in &outputs {
            let v = match g.output {
                Output::MaxVonMises => solved.peak_stress.as_ref().map(|p| p.0),
                Output::MaxDisplacement => solved.peak_displacement,
                Output::Mass => Some(solved.mass),
                _ => return Ok(failed("fieldcraft.goals.output_analysis", "That goal does not measure a stress study.")),
            };
            match v.filter(|v| v.is_finite()) {
                Some(v) => {
                    values.insert(g.id.clone(), v);
                }
                None => return Ok(failed("fieldcraft.goals.no_value", &format!("The solve gave no value for goal {}.", g.id))),
            }
        }
        (solved.seconds, solved.warnings)
    };
    if values.values().any(|v| !v.is_finite()) {
        return Ok(failed("fieldcraft.goals.no_value", "The solve gave a value that is not a number."));
    }
    Ok(EvaluateResult { ok: true, values, seconds, warnings, failure: None })
}

/// One table row for the Results panel.
pub fn row_text(p: &Point, unit: &str) -> String {
    let numbers: Vec<String> = p.values.iter().map(|(id, v)| format!("{id} {v:.3} {unit}")).collect();
    match p.status {
        PointStatus::Ok => numbers.join(", "),
        PointStatus::Failed => format!("failed: {}", p.message.as_deref().unwrap_or("no reason given")),
    }
}
