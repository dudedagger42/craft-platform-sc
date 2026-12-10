//! `goals@0` (draft): goal seeking and parameter sweeps, driven by the host.
//!
//! | method | kind | direction |
//! |---|---|---|
//! | `goals.parameters` | notify | host -> add-in: the design's parameters, when the list changes |
//! | `goals.plan` | request | host -> add-in: validate the study; the result is a [`Plan`] |
//! | `goals.evaluate` | request | host -> add-in: solve these trial bodies; the result is an [`EvaluateResult`] |
//! | `goals.point` | notify | host -> add-in: one finished point, for the add-in's table |
//! | `goals.end` | notify | host -> add-in: the run is over, and why |
//!
//! The host owns the design and the loop (see [`crate::seek`] for the seek); the add-in never
//! calls the host. Whether a goal is satisfied is decided by the host from relation and values.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::design::Body;

pub const GOALS: &str = "goals";
pub const MAJOR: u32 = 0;
pub const MINOR: u32 = 0;

pub const PARAMETERS: &str = "goals.parameters";
pub const PLAN: &str = "goals.plan";
pub const EVALUATE: &str = "goals.evaluate";
pub const POINT: &str = "goals.point";
pub const END: &str = "goals.end";

/// Most points of a sweep or a value list.
pub const MAX_POINTS: usize = 25;
/// Most evaluations of a seek, ends included.
pub const MAX_EVALS_CAP: u32 = 30;
/// Evaluations of a seek when the plan does not say.
pub const DEFAULT_MAX_EVALS: u32 = 12;
/// Most goals in a plan.
pub const MAX_GOALS: usize = 8;
/// Most parameters listed.
pub const MAX_PARAMETERS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    User,
    Feature,
    Sketch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Parameter {
    pub name: String,
    pub expression: String,
    pub value: f64,
    pub unit: String,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Parameters {
    pub parameters: Vec<Parameter>,
}

impl Parameters {
    pub fn check(&self) -> Result<(), String> {
        if self.parameters.len() > MAX_PARAMETERS {
            return Err(format!("{} parameters (at most {MAX_PARAMETERS})", self.parameters.len()));
        }
        match self.parameters.iter().find(|p| p.name.is_empty() || !p.value.is_finite()) {
            Some(p) => Err(format!("parameter `{}`: needs a name and a finite value", p.name)),
            None => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRequest {
    pub run: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Analysis {
    Stress,
    Flow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Output {
    MaxVonMises,
    MaxDisplacement,
    Mass,
    MaxVelocity,
    Drag,
    PressureDrop,
    MassFlow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Relation {
    #[serde(rename = "<")]
    Less,
    #[serde(rename = ">")]
    Greater,
    #[serde(rename = "=")]
    Equal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Prefer {
    Min,
    Max,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub output: Output,
    pub relation: Relation,
    pub target: f64,
    pub unit: String,
    /// For `=`; defaults to 2 for stress and 3 for flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_pct: Option<f64>,
    /// An absolute floor so a target of 0 works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abs_tolerance: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sweep {
    pub from: f64,
    pub to: f64,
    /// Points, ends included.
    pub steps: u32,
}

impl Sweep {
    /// The parameter value of every point.
    pub fn points(&self) -> Vec<f64> {
        let n = self.steps.max(1);
        if n == 1 {
            return vec![self.from];
        }
        (0..n).map(|i| if i == n - 1 { self.to } else { self.from + (self.to - self.from) * f64::from(i) / f64::from(n - 1) }).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeekSpec {
    pub goal: String,
    pub lo: f64,
    pub hi: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer: Option<Prefer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_evals: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abs_tolerance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_tol: Option<f64>,
}

/// Exactly one of the three, as a JSON object with that one key (`oneOf` of three `$ref`s).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Sweep(Sweep),
    Values(Vec<f64>),
    Seek(SeekSpec),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub run: String,
    pub analysis: Analysis,
    pub parameter: String,
    pub unit: String,
    pub mode: Mode,
    /// Flow: the grid spacing fixed for the whole run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_mm: Option<f64>,
    pub goals: Vec<Goal>,
}

fn non_negative(what: &str, v: Option<f64>) -> Result<(), String> {
    match v {
        Some(v) if !v.is_finite() || v < 0.0 => Err(format!("{what} must be a non-negative finite number")),
        _ => Ok(()),
    }
}

impl Plan {
    /// What the host checks before it runs a plan: counts, finite numbers, and that a seek names
    /// a goal of the plan.
    pub fn check(&self) -> Result<(), String> {
        if self.run.is_empty() || self.parameter.is_empty() {
            return Err("plan: run and parameter must be named".into());
        }
        if self.goals.is_empty() || self.goals.len() > MAX_GOALS {
            return Err(format!("plan: {} goals (1 to {MAX_GOALS})", self.goals.len()));
        }
        for (i, g) in self.goals.iter().enumerate() {
            if g.id.is_empty() || self.goals.iter().take(i).any(|h| h.id == g.id) {
                return Err("plan: goal ids must be non-empty and distinct".into());
            }
            if !g.target.is_finite() {
                return Err(format!("goal `{}`: target is not a finite number", g.id));
            }
            non_negative("tolerance_pct", g.tolerance_pct)?;
            non_negative("abs_tolerance", g.abs_tolerance)?;
        }
        if self.cell_mm.is_some_and(|c| !c.is_finite() || c <= 0.0) {
            return Err("plan: cell_mm must be positive".into());
        }
        match &self.mode {
            Mode::Sweep(s) => {
                if s.steps == 0 || s.steps as usize > MAX_POINTS || !s.from.is_finite() || !s.to.is_finite() {
                    return Err(format!("sweep: 1 to {MAX_POINTS} steps between finite ends"));
                }
            }
            Mode::Values(v) => {
                if v.is_empty() || v.len() > MAX_POINTS || v.iter().any(|x| !x.is_finite()) {
                    return Err(format!("values: 1 to {MAX_POINTS} finite numbers"));
                }
            }
            Mode::Seek(s) => {
                if !self.goals.iter().any(|g| g.id == s.goal) {
                    return Err(format!("seek: goal `{}` is not in the plan", s.goal));
                }
                if !s.lo.is_finite() || !s.hi.is_finite() || s.lo >= s.hi {
                    return Err("seek: needs finite lo < hi".into());
                }
                if s.max_evals.is_some_and(|m| !(2..=MAX_EVALS_CAP).contains(&m)) {
                    return Err(format!("seek: max_evals must be 2 to {MAX_EVALS_CAP}"));
                }
                non_negative("tolerance_pct", s.tolerance_pct)?;
                non_negative("abs_tolerance", s.abs_tolerance)?;
                non_negative("parameter_tol", s.parameter_tol)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evaluate {
    pub run: String,
    pub index: u32,
    pub value: f64,
    pub expression: String,
    /// The trial bodies. The add-in solves exactly these and never touches its own design state.
    pub bodies: Vec<Body>,
    /// Also send `values.show` / overlay for this point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show: Option<bool>,
}

impl Evaluate {
    pub fn check(&self) -> Result<(), String> {
        if self.bodies.is_empty() {
            return Err("evaluate: no bodies".into());
        }
        if !self.value.is_finite() {
            return Err("evaluate: value is not a finite number".into());
        }
        self.bodies.iter().try_for_each(Body::check)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluateResult {
    pub ok: bool,
    /// Goal id to number.
    pub values: BTreeMap<String, f64>,
    pub seconds: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

impl EvaluateResult {
    /// A result carries a number for every goal of the plan, finite, unless it failed.
    pub fn check(&self, plan: &Plan) -> Result<(), String> {
        if !self.seconds.is_finite() || self.seconds < 0.0 {
            return Err("evaluate result: seconds must be a non-negative finite number".into());
        }
        if !self.ok {
            return if self.failure.is_some() { Ok(()) } else { Err("evaluate result: failed without a failure".into()) };
        }
        for g in &plan.goals {
            match self.values.get(&g.id) {
                Some(v) if v.is_finite() => {}
                _ => return Err(format!("evaluate result: no finite value for goal `{}`", g.id)),
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointStatus {
    Ok,
    Failed,
}

/// How a point's parameter value was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Sweep,
    End,
    Secant,
    Bisection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub run: String,
    pub index: u32,
    pub value: f64,
    pub values: BTreeMap<String, f64>,
    pub status: PointStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndStatus {
    Done,
    Stopped,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Tolerance,
    Bracket,
    MaxEvals,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Best {
    pub index: u32,
    pub value: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct End {
    pub run: String,
    pub status: EndStatus,
    pub reason: StopReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best: Option<Best>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn plan(mode: Value) -> Plan {
        serde_json::from_value(json!({"run": "g", "analysis": "stress", "parameter": "p", "unit": "mm", "mode": mode,
            "goals": [{"id": "g1", "output": "max_von_mises", "relation": "<", "target": 100.0, "unit": "MPa"}]}))
        .unwrap()
    }

    #[test]
    fn the_valid_fixtures_parse_into_the_types() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../capabilities/goals/0/valid");
        let read = |p: std::path::PathBuf| serde_json::from_str::<Value>(&std::fs::read_to_string(p).unwrap()).unwrap();
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                for f in std::fs::read_dir(&path).unwrap() {
                    let v = read(f.unwrap().path());
                    match path.file_name().and_then(|n| n.to_str()) {
                        Some("Plan") => serde_json::from_value::<Plan>(v).unwrap().check().unwrap(),
                        Some("EvaluateResult") => drop(serde_json::from_value::<EvaluateResult>(v).unwrap()),
                        other => panic!("unexpected {other:?}"),
                    }
                    seen += 1;
                }
                continue;
            }
            let v = read(path);
            let p = v["params"].clone();
            match v["method"].as_str() {
                Some(PARAMETERS) => serde_json::from_value::<Parameters>(p).unwrap().check().unwrap(),
                Some(PLAN) => drop(serde_json::from_value::<PlanRequest>(p).unwrap()),
                Some(EVALUATE) => serde_json::from_value::<Evaluate>(p).unwrap().check().unwrap(),
                Some(POINT) => drop(serde_json::from_value::<Point>(p).unwrap()),
                Some(END) => drop(serde_json::from_value::<End>(p).unwrap()),
                other => panic!("unexpected method {other:?}"),
            }
            seen += 1;
        }
        assert_eq!(seen, 11);
    }

    #[test]
    fn mode_is_exactly_one_key() {
        assert!(matches!(plan(json!({"values": [1, 2]})).mode, Mode::Values(_)));
        assert!(matches!(plan(json!({"sweep": {"from": 1, "to": 2, "steps": 3}})).mode, Mode::Sweep(_)));
        let seek = plan(json!({"seek": {"goal": "g1", "lo": 1, "hi": 2}}));
        assert_eq!(seek.check(), Ok(()));
        assert_eq!(serde_json::to_value(&seek.mode).unwrap(), json!({"seek": {"goal": "g1", "lo": 1.0, "hi": 2.0}}));
        let two = json!({"run": "g", "analysis": "stress", "parameter": "p", "unit": "mm", "mode": {"values": [1], "seek": {"goal": "g1", "lo": 1, "hi": 2}}, "goals": []});
        assert!(serde_json::from_value::<Plan>(two).is_err());
        assert!(
            serde_json::from_value::<Plan>(json!({"run": "g", "analysis": "stress", "parameter": "p", "unit": "mm", "mode": {}, "goals": []}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<Plan>(json!({"run": "g", "analysis": "stress", "parameter": "p", "unit": "mm", "mode": "auto", "goals": []}))
                .is_err()
        );
    }

    #[test]
    fn enums_use_the_wire_spelling() {
        let g: Goal = serde_json::from_value(json!({"id": "a", "output": "pressure_drop", "relation": "=", "target": 0, "unit": "Pa"})).unwrap();
        assert_eq!((g.output, g.relation), (Output::PressureDrop, Relation::Equal));
        for bad in [
            json!({"id": "a", "output": "nope", "relation": "<", "target": 0, "unit": "Pa"}),
            json!({"id": "a", "output": "mass", "relation": "<=", "target": 0, "unit": "Pa"}),
        ] {
            assert!(serde_json::from_value::<Goal>(bad).is_err());
        }
        assert!(serde_json::from_value::<End>(json!({"run": "g", "status": "done", "reason": "gave_up"})).is_err());
        assert_eq!(serde_json::to_value(StopReason::MaxEvals).unwrap(), json!("max_evals"));
    }

    #[test]
    fn hostile_plans_are_refused() {
        let seek = |extra: Value| {
            let mut s = json!({"goal": "g1", "lo": 4, "hi": 20});
            s.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            plan(json!({ "seek": s }))
        };
        let refused = |p: Plan, what: &str| {
            let e = p.check().unwrap_err();
            assert!(e.contains(what), "{e} should mention {what}");
        };
        refused(seek(json!({"max_evals": 31})), "max_evals");
        refused(seek(json!({"max_evals": 1})), "max_evals");
        refused(seek(json!({"goal": "zz"})), "not in the plan");
        refused(seek(json!({"lo": 20, "hi": 4})), "lo < hi");
        refused(seek(json!({"abs_tolerance": -1})), "abs_tolerance");
        refused(plan(json!({"values": (0..26).collect::<Vec<_>>()})), "values");
        refused(plan(json!({"values": []})), "values");
        refused(plan(json!({"sweep": {"from": 1, "to": 2, "steps": 0}})), "sweep");
        refused(plan(json!({"sweep": {"from": 1, "to": 2, "steps": 26}})), "sweep");
        let mut p = plan(json!({"values": [1]}));
        p.goals.push(p.goals[0].clone());
        refused(p, "distinct");
        let mut p = plan(json!({"values": [1]}));
        p.goals[0].target = f64::INFINITY;
        refused(p, "finite");
        // 1e309 does not even parse
        assert!(serde_json::from_str::<Goal>(r#"{"id":"a","output":"mass","relation":"<","target":1e309,"unit":"kg"}"#).is_err());
    }

    #[test]
    fn evaluate_and_its_result_are_checked() {
        let e: Evaluate = serde_json::from_value(json!({"run": "g", "index": 0, "value": 1, "expression": "1", "bodies": []})).unwrap();
        assert!(e.check().unwrap_err().contains("no bodies"));
        let p = plan(json!({"values": [1]}));
        let ok = |v: Value| serde_json::from_value::<EvaluateResult>(v).unwrap();
        assert_eq!(ok(json!({"ok": true, "values": {"g1": 97.2}, "seconds": 1})).check(&p), Ok(()));
        assert!(ok(json!({"ok": true, "values": {}, "seconds": 1})).check(&p).unwrap_err().contains("g1"));
        assert!(ok(json!({"ok": false, "values": {}, "seconds": 1})).check(&p).unwrap_err().contains("failure"));
        assert!(ok(json!({"ok": true, "values": {"g1": 1}, "seconds": -1})).check(&p).is_err());
        assert!(serde_json::from_str::<EvaluateResult>(r#"{"ok":true,"values":{"g1":1e309},"seconds":1}"#).is_err());
    }

    #[test]
    fn sweep_points_include_both_ends() {
        assert_eq!(Sweep { from: 4.0, to: 12.0, steps: 5 }.points(), vec![4.0, 6.0, 8.0, 10.0, 12.0]);
        assert_eq!(Sweep { from: 4.0, to: 12.0, steps: 1 }.points(), vec![4.0]);
        assert_eq!(Sweep { from: 1.0, to: 0.1, steps: 2 }.points(), vec![1.0, 0.1]);
    }

    #[test]
    fn parameters_are_checked() {
        let p = |v: Value| serde_json::from_value::<Parameters>(v).unwrap();
        assert!(p(json!({"parameters": [{"name": "a", "expression": "1", "value": 1, "unit": "mm", "source": "user"}]})).check().is_ok());
        assert!(
            serde_json::from_value::<Parameters>(
                json!({"parameters": [{"name": "a", "expression": "1", "value": 1, "unit": "mm", "source": "driven"}]})
            )
            .is_err()
        );
        assert!(p(json!({"parameters": [{"name": "", "expression": "1", "value": 1, "unit": "mm", "source": "user"}]})).check().is_err());
    }
}
