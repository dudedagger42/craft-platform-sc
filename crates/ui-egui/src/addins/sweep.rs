//! The goals sweep driver (RESULTS-GOALS.md section 3, M6).
//!
//! The host owns the design and the loop; the add-in only validates the study (`goals.plan`) and
//! solves the bodies it is sent (`goals.evaluate`). For each value of the swept parameter a copy
//! of the design as it was when the run started gets its own stop flag and is rebuilt on a worker
//! thread with the parameter changed; the rebuilt bodies travel inside the evaluate request (no
//! `design.bodies` is sent during a run). The real design is never touched until Apply best.
//!
//! The driver knows nothing about egui or the add-in's process: it talks through [`Port`], which
//! the host backs with the process and the tests with a fake.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use craft_addin_host::craft_channel::design::Body;
use craft_addin_host::craft_channel::goals as gw;
use craft_addin_host::craft_channel::seek;
use serde_json::{Value, json};
use solidcraft_engine::Session;

/// What the add-in answered a request with.
pub(crate) enum Answer {
    Ok(Value),
    /// A refusal or failure with its words.
    Refused(String),
    /// The request was cancelled.
    Stopped,
}

/// How the driver talks to the add-in.
pub(crate) trait Port {
    fn request(&mut self, method: &str, params: Value) -> u64;
    /// `None` while the add-in has not answered.
    fn poll(&mut self, ticket: u64) -> Option<Answer>;
    fn notify(&mut self, method: &str, params: Value);
    fn cancel(&mut self, ticket: u64);
}

/// One point of the table.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub index: u32,
    pub value: f64,
    pub values: BTreeMap<String, f64>,
    /// Why the point has no numbers (a failed feature, a refused solve).
    pub failure: Option<String>,
    pub seconds: f64,
    /// How the value was chosen: a sweep point, an end of a seek's range, a secant or a bisection step.
    pub step: gw::Step,
}

impl Row {
    pub fn ok(&self) -> bool {
        self.failure.is_none()
    }
}

/// A rebuilt point as the worker returns it.
pub(crate) enum Built {
    Bodies(Vec<Body>),
    Failed(String),
    /// Its own Stop was pressed: the point is discarded.
    Stopped,
}

enum Phase {
    Planning(u64),
    Idle,
    Building { rx: Receiver<Built>, trip: Box<dyn Fn()>, index: u32, value: f64, started: Instant },
    Evaluating { ticket: u64, index: u32, value: f64, started: Instant },
    Done,
}

/// Three failed points in a row end the run.
const MAX_FAILURES_IN_A_ROW: u32 = 3;

pub(crate) struct Sweep {
    pub run: String,
    pub plan: Option<gw::Plan>,
    phase: Phase,
    values: Vec<f64>,
    pub rows: Vec<Row>,
    /// The design as it was when the run started; every point is a copy of it.
    snapshot: Session,
    /// Its undo and redo depth: a different one later means the user edited the design.
    mark: (usize, usize),
    /// Why the results no longer describe the design on screen, when they do not.
    pub stale: Option<String>,
    pub end: Option<gw::End>,
    fails: u32,
    pub status: String,
    /// Apply best was pressed: the design now has the parameter's best value.
    pub applied: bool,
    /// A seek's search and the answer it ended with; the table marks each point's step.
    seek: Option<seek::Seek>,
    seek_goal: String,
    pub outcome: Option<seek::Outcome>,
    pending_step: gw::Step,
}

/// Whether `value` meets `goal`.
pub(crate) fn satisfied(goal: &gw::Goal, value: f64) -> bool {
    let tolerance = (goal.tolerance_pct.unwrap_or(2.0) / 100.0 * goal.target.abs()).max(goal.abs_tolerance.unwrap_or(0.0));
    match goal.relation {
        gw::Relation::Less => value < goal.target,
        gw::Relation::Greater => value > goal.target,
        gw::Relation::Equal => (value - goal.target).abs() <= tolerance,
    }
}

/// `value` as the expression the parameter takes.
pub(crate) fn expression(value: f64, unit: &str) -> String {
    let n = format!("{value}");
    if unit.is_empty() { n } else { format!("{n} {unit}") }
}

/// Rebuilds `trial` (a copy with its own stop flag) with the parameter changed, reads it through
/// `rebuild_regression` against `base`, and returns the closed bodies. A rebuild that was stopped
/// is `Stopped` whatever it reported: a stopped rebuild comes back Ok with its cancelled features
/// failed, so it is never read as a result.
pub(crate) fn build(mut trial: Session, base: &Session, name: &str, expression: &str) -> Built {
    let flag = trial.stop_token();
    let changed = flag.within(|| trial.execute("parameters.change", &json!({"changes": {name: expression}})));
    if flag.is_stopped() {
        return Built::Stopped;
    }
    if let Err(e) = changed {
        return Built::Failed(e.to_string());
    }
    if let Some(why) = base.rebuild_regression(&trial) {
        return Built::Failed(why);
    }
    if flag.is_stopped() {
        return Built::Stopped;
    }
    let bodies = wire_bodies(&trial);
    if bodies.is_empty() { Built::Failed("the rebuilt design has no closed solid body".into()) } else { Built::Bodies(bodies) }
}

/// The closed bodies of a rebuilt design as the add-in is sent them (one revision per point).
fn wire_bodies(s: &Session) -> Vec<Body> {
    let world = crate::open_meshing::session_world(s);
    world.bodies.iter().filter(|b| b.is_closed()).take(16).enumerate().filter_map(|(i, b)| super::wire_body(b, &b.mesh(), i as u64 + 1)).collect()
}

/// `build`, and once more on `spare` with the value moved by a part in 10^12 when the rebuild
/// failed as "cancelled" although this run was not stopped. A rebuild that was stopped part way
/// (an earlier run's Stop) leaves its cancelled result cached for those exact inputs, so the same
/// value later fails the same way; the nudged value is another input and rebuilds.
pub(crate) fn build_with_retry(trial: Session, spare: Session, base: &Session, name: &str, value: f64, unit: &str) -> Built {
    let first = build(trial, base, name, &expression(value, unit));
    match first {
        Built::Failed(why) if why.contains("cancelled") && !spare.stop_token().is_stopped() => {
            build(spare, base, name, &expression(value * (1.0 + 1e-12), unit))
        }
        other => other,
    }
}

impl Sweep {
    /// Starts a run: sends `goals.plan` and waits for the add-in's plan.
    pub fn start(_addin: &str, run: &str, snapshot: Session, mark: (usize, usize), port: &mut dyn Port) -> Sweep {
        let ticket = port.request(gw::PLAN, json!({"run": run}));
        Sweep {
            run: run.to_owned(),
            plan: None,
            phase: Phase::Planning(ticket),
            values: Vec::new(),
            rows: Vec::new(),
            snapshot,
            mark,
            stale: None,
            end: None,
            fails: 0,
            status: "Planning the run...".into(),
            applied: false,
            seek: None,
            seek_goal: String::new(),
            outcome: None,
            pending_step: gw::Step::Sweep,
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self.phase, Phase::Done)
    }

    /// Advances the run one step: reads an answer or a finished rebuild, or starts the next
    /// point. `edited` is the real design's undo and redo depth now.
    pub fn pump(&mut self, port: &mut dyn Port, edited: (usize, usize)) {
        if self.stale.is_none() && edited != self.mark && self.active() {
            self.stale = Some("The design was edited during the run: these results are for the design as it was when the run started.".into());
        }
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Planning(ticket) => match port.poll(ticket) {
                None => self.phase = Phase::Planning(ticket),
                Some(Answer::Ok(v)) => self.take_plan(v, port),
                Some(Answer::Refused(m)) => self.finish(port, gw::EndStatus::Failed, gw::StopReason::Failed, Some(m)),
                Some(Answer::Stopped) => self.finish(port, gw::EndStatus::Stopped, gw::StopReason::Stopped, None),
            },
            Phase::Idle => self.dispatch(port),
            Phase::Building { rx, trip, index, value, started } => match rx.try_recv() {
                Err(TryRecvError::Empty) => self.phase = Phase::Building { rx, trip, index, value, started },
                Err(TryRecvError::Disconnected) => self.record_failure(port, index, value, "the rebuild stopped without an answer".into(), started),
                Ok(Built::Stopped) => self.finish(port, gw::EndStatus::Stopped, gw::StopReason::Stopped, None),
                Ok(Built::Failed(why)) => self.record_failure(port, index, value, why, started),
                Ok(Built::Bodies(bodies)) => {
                    let unit = self.plan.as_ref().map(|p| p.unit.clone()).unwrap_or_default();
                    let evaluate = gw::Evaluate { run: self.run.clone(), index, value, expression: expression(value, &unit), bodies, show: None };
                    let ticket = port.request(gw::EVALUATE, serde_json::to_value(&evaluate).unwrap_or(Value::Null));
                    self.status = format!("Solving point {} of {}...", index + 1, self.of());
                    self.phase = Phase::Evaluating { ticket, index, value, started };
                }
            },
            Phase::Evaluating { ticket, index, value, started } => match port.poll(ticket) {
                None => self.phase = Phase::Evaluating { ticket, index, value, started },
                Some(Answer::Ok(v)) => self.take_result(port, index, value, v, started),
                Some(Answer::Refused(m)) => self.record_failure(port, index, value, m, started),
                Some(Answer::Stopped) => self.finish(port, gw::EndStatus::Stopped, gw::StopReason::Stopped, None),
            },
            Phase::Done => {}
        }
    }

    /// The points the run will make at most (a seek: its evaluation cap).
    fn of(&self) -> String {
        match (&self.plan, &self.seek) {
            (Some(p), Some(_)) => match &p.mode {
                gw::Mode::Seek(s) => format!("at most {}", s.max_evals.unwrap_or(gw::DEFAULT_MAX_EVALS)),
                _ => String::new(),
            },
            _ => self.values.len().to_string(),
        }
    }

    fn take_plan(&mut self, v: Value, port: &mut dyn Port) {
        let plan = serde_json::from_value::<gw::Plan>(v).map_err(|e| e.to_string()).and_then(|p| p.check().map(|()| p));
        let plan = match plan {
            Ok(p) if p.run == self.run => p,
            Ok(_) => return self.finish(port, gw::EndStatus::Failed, gw::StopReason::Failed, Some("the add-in planned a different run".into())),
            Err(e) => return self.finish(port, gw::EndStatus::Failed, gw::StopReason::Failed, Some(format!("the plan is not valid: {e}"))),
        };
        self.values = match &plan.mode {
            gw::Mode::Sweep(s) => s.points(),
            gw::Mode::Values(v) => v.clone(),
            gw::Mode::Seek(spec) => {
                let started = seek::SeekParams::from_plan(&plan).map(|mut p| {
                    // Flow: the grid is fixed for the run, so a bracket narrower than a cell is noise.
                    if let (gw::Analysis::Flow, Some(cell), "mm") = (plan.analysis, plan.cell_mm, plan.unit.as_str()) {
                        p.parameter_tol = p.parameter_tol.max(cell);
                    }
                    p
                });
                match started.and_then(seek::Seek::new) {
                    Ok(sk) => {
                        self.seek = Some(sk);
                        self.seek_goal = spec.goal.clone();
                        Vec::new()
                    }
                    Err(e) => {
                        self.plan = Some(plan);
                        return self.finish(port, gw::EndStatus::Failed, gw::StopReason::Failed, Some(e));
                    }
                }
            }
        };
        self.plan = Some(plan);
        self.phase = Phase::Idle;
    }

    fn dispatch(&mut self, port: &mut dyn Port) {
        let (value, step) = match &self.seek {
            Some(sk) => match sk.next() {
                seek::Next::Evaluate { value, step } => (value, step),
                seek::Next::Done(outcome) => return self.finish_seek(port, outcome),
            },
            None => match self.values.get(self.rows.len()) {
                Some(v) => (*v, gw::Step::Sweep),
                None => return self.finish(port, gw::EndStatus::Done, gw::StopReason::MaxEvals, None),
            },
        };
        self.pending_step = step;
        let index = self.rows.len() as u32;
        let (name, unit) = self.plan.as_ref().map(|p| (p.parameter.clone(), p.unit.clone())).unwrap_or_default();
        // The copies are made here, on the window thread (cheap), and moved to the worker.
        let trial = self.snapshot.scratch_with_own_stop();
        let spare = self.snapshot.scratch_with_own_stop();
        let base = self.snapshot.scratch();
        let (flag, spare_flag) = (trial.stop_token(), spare.stop_token());
        let trip = Box::new(move || {
            flag.stop();
            spare_flag.stop();
        });
        let (tx, rx) = mpsc::channel();
        let expr = expression(value, &unit);
        std::thread::spawn(move || {
            let _ = tx.send(build_with_retry(trial, spare, &base, &name, value, &unit));
        });
        self.status = format!("Rebuilding point {} of {} ({} = {})...", index + 1, self.of(), self.plan.as_ref().map_or("", |p| &p.parameter), expr);
        self.phase = Phase::Building { rx, trip, index, value, started: Instant::now() };
    }

    fn take_result(&mut self, port: &mut dyn Port, index: u32, value: f64, v: Value, started: Instant) {
        let Some(plan) = self.plan.clone() else { return };
        let result = serde_json::from_value::<gw::EvaluateResult>(v).map_err(|e| e.to_string()).and_then(|r| r.check(&plan).map(|()| r));
        match result {
            Ok(r) if r.ok => {
                self.fails = 0;
                let goal = r.values.get(&self.seek_goal).copied();
                let step = self.pending_step;
                self.push_row(port, Row { index, value, values: r.values, failure: None, seconds: started.elapsed().as_secs_f64(), step });
                if let Some(sk) = self.seek.as_mut() {
                    match goal {
                        Some(g) => sk.report(g),
                        None => sk.fail("the add-in's answer lacks the seek's goal"),
                    }
                }
                self.phase = Phase::Idle;
            }
            Ok(r) => {
                let why = r.failure.map_or_else(|| "the add-in could not solve this point".to_owned(), |f| f.message);
                self.record_failure(port, index, value, why, started);
            }
            Err(e) => self.record_failure(port, index, value, format!("the add-in's answer is not valid: {e}"), started),
        }
    }

    fn record_failure(&mut self, port: &mut dyn Port, index: u32, value: f64, why: String, started: Instant) {
        self.fails += 1;
        let step = self.pending_step;
        self.push_row(
            port,
            Row { index, value, values: BTreeMap::new(), failure: Some(why.clone()), seconds: started.elapsed().as_secs_f64(), step },
        );
        if let Some(sk) = self.seek.as_mut() {
            // In a seek a failed point ends the run with that point as the reason.
            sk.fail(&why);
            let at = expression(value, self.plan.as_ref().map_or("", |p| p.unit.as_str()));
            let outcome = match sk.next() {
                seek::Next::Done(o) => Some(o),
                seek::Next::Evaluate { .. } => None,
            };
            self.outcome = outcome;
            return self.finish(
                port,
                gw::EndStatus::Failed,
                gw::StopReason::Failed,
                Some(format!("{} = {at} failed: {why}", self.plan.as_ref().map_or("", |p| p.parameter.as_str()))),
            );
        }
        if self.fails >= MAX_FAILURES_IN_A_ROW {
            self.finish(
                port,
                gw::EndStatus::Failed,
                gw::StopReason::Failed,
                Some(format!("{MAX_FAILURES_IN_A_ROW} points failed in a row; the last: {why}")),
            );
        } else {
            self.phase = Phase::Idle;
        }
    }

    fn push_row(&mut self, port: &mut dyn Port, row: Row) {
        let point = gw::Point {
            run: self.run.clone(),
            index: row.index,
            value: row.value,
            values: row.values.clone(),
            status: if row.ok() { gw::PointStatus::Ok } else { gw::PointStatus::Failed },
            step: Some(row.step),
            message: row.failure.clone(),
        };
        port.notify(gw::POINT, serde_json::to_value(&point).unwrap_or(Value::Null));
        self.rows.push(row);
    }

    /// The best satisfying point: every goal met, the first goal's number nearest its target.
    pub fn best(&self) -> Option<&Row> {
        if let Some(p) = self.outcome.as_ref().and_then(|o| o.best) {
            return self.rows.iter().find(|r| r.ok() && r.value == p.value);
        }
        let plan = self.plan.as_ref()?;
        let first = plan.goals.first()?;
        self.rows.iter().filter(|r| r.ok() && plan.goals.iter().all(|g| r.values.get(&g.id).is_some_and(|v| satisfied(g, *v)))).min_by(|a, b| {
            let gap = |r: &Row| (r.values.get(&first.id).copied().unwrap_or(f64::INFINITY) - first.target).abs();
            gap(a).total_cmp(&gap(b))
        })
    }

    /// A seek is over: its answer, with the words of the seek itself.
    fn finish_seek(&mut self, port: &mut dyn Port, outcome: seek::Outcome) {
        let (reason, message) = (outcome.reason, outcome.message.clone());
        self.outcome = Some(outcome);
        self.finish(port, gw::EndStatus::Done, reason, Some(message));
    }

    fn finish(&mut self, port: &mut dyn Port, status: gw::EndStatus, reason: gw::StopReason, message: Option<String>) {
        let best = self.best().map(|r| gw::Best { index: r.index, value: r.value, values: r.values.clone() });
        let end = gw::End { run: self.run.clone(), status, reason, best, message: message.clone() };
        port.notify(gw::END, serde_json::to_value(&end).unwrap_or(Value::Null));
        self.status = match (status, &message) {
            (gw::EndStatus::Done, Some(m)) => format!("Done after {} points: {m}", self.rows.len()),
            (gw::EndStatus::Done, None) => format!("Done: {} points.", self.rows.len()),
            (gw::EndStatus::Stopped, _) => format!("Stopped after {} points.", self.rows.len()),
            (gw::EndStatus::Interrupted, Some(m)) => format!("The add-in stopped: {m}"),
            (_, Some(m)) => format!("Ended: {m}"),
            (_, None) => "Ended.".into(),
        };
        self.end = Some(end);
        self.phase = Phase::Done;
    }

    /// The Stop button: the point being rebuilt or solved is discarded (the rebuild stops through
    /// its own flag, the solve through `core.cancel`), the points done stay, the design is as it
    /// was.
    pub fn stop(&mut self, port: &mut dyn Port) {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Done => return,
            Phase::Planning(t) | Phase::Evaluating { ticket: t, .. } => port.cancel(t),
            Phase::Building { trip, .. } => trip(),
            Phase::Idle => {}
        }
        self.finish(port, gw::EndStatus::Stopped, gw::StopReason::Stopped, None);
    }

    /// The add-in exited: the run is interrupted, the table stays.
    pub fn interrupted(&mut self, port: &mut dyn Port, reason: &str) {
        if let Phase::Building { trip, .. } = std::mem::replace(&mut self.phase, Phase::Done) {
            trip();
        }
        if self.end.is_none() {
            self.finish(port, gw::EndStatus::Interrupted, gw::StopReason::Failed, Some(reason.to_owned()));
        }
    }

    /// What Apply best does: the parameter and the expression to give it, or why it cannot.
    pub fn apply_best(&self) -> Result<(String, String), String> {
        if self.active() {
            return Err("The run is still going.".into());
        }
        if self.applied {
            return Err("The best point is already applied.".into());
        }
        if let Some(why) = &self.stale {
            return Err(why.clone());
        }
        let plan = self.plan.as_ref().ok_or("There is no plan.")?;
        let best = self.best().ok_or("No point met the goal.")?;
        if let Some(o) = &self.outcome {
            let met = plan.goals.iter().find(|g| g.id == self.seek_goal).is_some_and(|g| best.values.get(&g.id).is_some_and(|v| satisfied(g, *v)));
            let usable = match o.verdict {
                seek::Verdict::Found | seek::Verdict::WholeRange => true,
                seek::Verdict::Incomplete => met,
                seek::Verdict::NotReachable => false,
            };
            if !usable {
                return Err(o.message.clone());
            }
        }
        Ok((plan.parameter.clone(), expression(best.value, &plan.unit)))
    }
}

/// A step's word in the table.
fn step_name(step: gw::Step) -> &'static str {
    match step {
        gw::Step::Sweep => "sweep",
        gw::Step::End => "end",
        gw::Step::Secant => "secant",
        gw::Step::Bisection => "bisection",
    }
}

/// What the docked panel asked for this frame.
#[derive(Default)]
pub(crate) struct PanelAction {
    pub stop: bool,
    pub apply: bool,
    pub copy: Option<String>,
}

/// The table as CSV: the parameter, each goal's number, and the status.
pub(crate) fn csv(sw: &Sweep) -> String {
    let Some(plan) = &sw.plan else { return String::new() };
    let mut out = format!("point,{}", plan.parameter);
    for g in &plan.goals {
        out.push_str(&format!(",{}", g.id));
    }
    out.push_str(",step,status\n");
    for r in &sw.rows {
        out.push_str(&format!("{},{}", r.index + 1, r.value));
        for g in &plan.goals {
            out.push_str(&r.values.get(&g.id).map_or(",".to_owned(), |v| format!(",{v}")));
        }
        out.push_str(&format!(",{},{}\n", step_name(r.step), r.failure.as_deref().unwrap_or("ok").replace(',', ";")));
    }
    out
}

const SERIES: [egui::Color32; 4] = [
    egui::Color32::from_rgb(90, 170, 255),
    egui::Color32::from_rgb(255, 176, 64),
    egui::Color32::from_rgb(130, 210, 130),
    egui::Color32::from_rgb(220, 120, 200),
];

/// The docked Goals panel's contents: the status line with Stop, Apply best and Copy table, the
/// table (one row per point, green where every goal is met, red where not, failures with their
/// reason), and a chart of every goal against its target (the 1.0 line) over the parameter.
pub(crate) fn panel(ui: &mut egui::Ui, sw: &Sweep) -> PanelAction {
    let mut act = PanelAction::default();
    let green = egui::Color32::from_rgb(90, 190, 110);
    let red = egui::Color32::from_rgb(230, 90, 80);
    ui.horizontal(|ui| {
        ui.strong("Goals");
        ui.label(&sw.status);
        if sw.active() {
            let r = crate::ui_kit::button(ui, "Stop", crate::ui_kit::Button::Small);
            crate::scenario::publish_target("addin:goals-stop", r.rect);
            act.stop = r.clicked();
        } else {
            let can = sw.apply_best();
            let r = ui.add_enabled_ui(can.is_ok(), |ui| crate::ui_kit::button(ui, "Apply best", crate::ui_kit::Button::Small)).inner;
            crate::scenario::publish_target("addin:goals-apply", r.rect);
            let r = match &can {
                Ok((name, expr)) => r.on_hover_text(format!("Sets {name} to {expr} (one undo step)")),
                Err(why) => r.on_disabled_hover_text(why),
            };
            act.apply = r.clicked() && can.is_ok();
        }
        if !sw.rows.is_empty() {
            let r = crate::ui_kit::button(ui, "Copy table", crate::ui_kit::Button::Small);
            crate::scenario::publish_target("addin:goals-copy", r.rect);
            if r.clicked() {
                act.copy = Some(csv(sw));
            }
        }
    });
    if let Some(why) = &sw.stale {
        ui.colored_label(egui::Color32::from_rgb(230, 170, 60), format!("Computed on an earlier design: {why}"));
    }
    let Some(plan) = &sw.plan else { return act };
    let best = sw.best().map(|r| r.index);
    ui.horizontal_top(|ui| {
        egui::Grid::new("goals-table").striped(true).num_columns(plan.goals.len() + 4).show(ui, |ui| {
            ui.strong("#");
            ui.strong(format!("{} ({})", plan.parameter, plan.unit));
            for g in &plan.goals {
                let rel = match g.relation {
                    gw::Relation::Less => "<",
                    gw::Relation::Greater => ">",
                    gw::Relation::Equal => "=",
                };
                ui.strong(format!("{:?} {rel} {} {}", g.output, g.target, g.unit));
            }
            ui.strong("step");
            ui.strong("");
            ui.end_row();
            for r in &sw.rows {
                let met = r.ok() && plan.goals.iter().all(|g| r.values.get(&g.id).is_some_and(|v| satisfied(g, *v)));
                let colour = if met { green } else { red };
                ui.label(format!("{}{}", r.index + 1, if best == Some(r.index) { " *" } else { "" }));
                ui.label(format!("{:.4}", r.value));
                for g in &plan.goals {
                    match (r.values.get(&g.id), &r.failure) {
                        (Some(v), _) => ui.colored_label(colour, format!("{v:.4}")),
                        (None, Some(_)) => ui.colored_label(red, "failed"),
                        (None, None) => ui.label("-"),
                    };
                }
                ui.label(step_name(r.step));
                ui.label(r.failure.as_deref().unwrap_or(if met { "met" } else { "not met" }));
                ui.end_row();
            }
        });
        chart(ui, plan, &sw.rows, best);
    });
    act
}

/// Every goal's number over its target (so 1.0 is the limit) against the parameter, the best
/// point ringed.
fn chart(ui: &mut egui::Ui, plan: &gw::Plan, rows: &[Row], best: Option<u32>) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width().clamp(260.0, 420.0), 120.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    let norm = |g: &gw::Goal, v: f64| if g.target.abs() > 1e-12 { v / g.target } else { v };
    let pts: Vec<(f64, usize, f64)> = rows
        .iter()
        .flat_map(|r| plan.goals.iter().enumerate().filter_map(move |(i, g)| r.values.get(&g.id).map(|v| (r.value, i, norm(g, *v)))))
        .collect();
    if pts.is_empty() {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, "no points yet", egui::FontId::proportional(12.0), ui.visuals().weak_text_color());
        return;
    }
    let mut pts = pts;
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (x0, x1) = pts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), q| (a.min(q.0), b.max(q.0)));
    let (y0, y1) = pts.iter().fold((1.0_f64, 1.0_f64), |(a, b), q| (a.min(q.2), b.max(q.2)));
    let (y0, y1) = (y0 - 0.1 * (y1 - y0).max(0.2), y1 + 0.1 * (y1 - y0).max(0.2));
    let inner = rect.shrink(8.0);
    let at = |x: f64, y: f64| {
        egui::pos2(
            inner.left() + inner.width() * ((x - x0) / (x1 - x0).max(1e-12)) as f32,
            inner.bottom() - inner.height() * ((y - y0) / (y1 - y0).max(1e-12)) as f32,
        )
    };
    p.line_segment([at(x0, 1.0), at(x1, 1.0)], egui::Stroke::new(1.0, ui.visuals().weak_text_color()));
    for (i, _) in plan.goals.iter().enumerate() {
        let line: Vec<egui::Pos2> = pts.iter().filter(|q| q.1 == i).map(|q| at(q.0, q.2)).collect();
        if line.len() > 1 {
            p.add(egui::Shape::line(line.clone(), egui::Stroke::new(2.0, SERIES[i % SERIES.len()])));
        }
        for pos in line {
            p.circle_filled(pos, 3.0, SERIES[i % SERIES.len()]);
        }
    }
    if let Some(r) = best.and_then(|b| rows.iter().find(|r| r.index == b))
        && let Some(g) = plan.goals.first()
        && let Some(v) = r.values.get(&g.id)
    {
        p.circle_stroke(at(r.value, norm(g, *v)), 6.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use super::*;

    /// A plate with a wall whose thickness is the parameter `t` (the bracket stand-in).
    pub(crate) fn bracket() -> Session {
        let mut s = Session::default();
        let run = |s: &mut Session, id: &str, p: Value| s.execute(id, &p).unwrap_or_else(|e| panic!("{id}: {e}"));
        run(&mut s, "parameters.add", json!({"name": "t", "expression": "8 mm"}));
        run(&mut s, "solid.box", json!({"length": 60, "width": 40, "height": "t", "corner": [0, 0, 0], "name": "Plate"}));
        run(&mut s, "solid.box", json!({"length": "t", "width": 40, "height": 50, "corner": [0, 0, 0], "operation": "join"}));
        s
    }

    /// The volume of the first wire body, mm3: the fake add-in's "goal".
    pub(crate) fn volume(body: &Value) -> f64 {
        let p: Vec<f64> = body["positions"].as_array().unwrap().iter().filter_map(Value::as_f64).collect();
        let t: Vec<usize> = body["triangles"].as_array().unwrap().iter().filter_map(|v| v.as_u64().map(|n| n as usize)).collect();
        let at = |i: usize| [p[3 * i], p[3 * i + 1], p[3 * i + 2]];
        t.chunks(3)
            .map(|c| {
                let (a, b, d) = (at(c[0]), at(c[1]), at(c[2]));
                (a[0] * (b[1] * d[2] - b[2] * d[1]) - a[1] * (b[0] * d[2] - b[2] * d[0]) + a[2] * (b[0] * d[1] - b[1] * d[0])) / 6.0
            })
            .sum::<f64>()
            .abs()
    }

    pub(crate) fn plan(mode: Value) -> Value {
        json!({"run": "g-1", "analysis": "stress", "parameter": "t", "unit": "mm", "mode": mode,
            "goals": [{"id": "g1", "output": "mass", "relation": "<", "target": 22000.0, "unit": "mm3"}]})
    }

    #[derive(Default)]
    pub(crate) struct Fake {
        pub plan: Value,
        pub sent: Vec<(String, Value)>,
        pub notes: Vec<(String, Value)>,
        pub cancelled: Vec<u64>,
        next: u64,
        answers: HashMap<u64, Answer>,
        /// Evaluate requests from this index on are never answered.
        pub hold_from: Option<u32>,
    }

    impl Fake {
        pub(crate) fn new(plan: Value) -> Fake {
            Fake { plan, ..Fake::default() }
        }
    }

    impl Port for Fake {
        fn request(&mut self, method: &str, params: Value) -> u64 {
            self.next += 1;
            let ticket = self.next;
            let answer = match method {
                m if m == gw::PLAN => Some(Answer::Ok(self.plan.clone())),
                m if m == gw::EVALUATE => {
                    let index = params["index"].as_u64().unwrap() as u32;
                    if self.hold_from.is_some_and(|h| index >= h) {
                        None
                    } else {
                        let v = volume(&params["bodies"][0]);
                        Some(Answer::Ok(json!({"ok": true, "values": {"g1": v}, "seconds": 0.0, "warnings": []})))
                    }
                }
                _ => None,
            };
            self.sent.push((method.to_owned(), params));
            if let Some(a) = answer {
                self.answers.insert(ticket, a);
            }
            ticket
        }
        fn poll(&mut self, ticket: u64) -> Option<Answer> {
            self.answers.remove(&ticket)
        }
        fn notify(&mut self, method: &str, params: Value) {
            self.notes.push((method.to_owned(), params));
        }
        fn cancel(&mut self, ticket: u64) {
            self.cancelled.push(ticket);
        }
    }

    pub(crate) fn mark(s: &Session) -> (usize, usize) {
        (s.undo.len(), s.redo.len())
    }

    pub(crate) fn drive(sw: &mut Sweep, port: &mut Fake, real: &Session) {
        let until = Instant::now() + Duration::from_secs(120);
        while sw.active() && Instant::now() < until {
            sw.pump(port, mark(real));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn methods(f: &Fake) -> Vec<&str> {
        f.sent.iter().map(|(m, _)| m.as_str()).collect()
    }

    #[test]
    fn a_sweep_rebuilds_each_point_off_the_design_and_sends_the_bodies_inside_the_evaluate() {
        let real = bracket();
        let before = (mark(&real), real.doc.param("t").map(|p| p.expr.clone()));
        let mut port = Fake { plan: plan(json!({"values": [4.0, 5.0, 6.0, 8.0]})), ..Fake::default() };
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        drive(&mut sw, &mut port, &real);
        // The channel saw the plan, then four evaluates each carrying its own bodies (the host
        // sends no design.bodies on this port at all), then the table and the end.
        assert_eq!(methods(&port), ["goals.plan", "goals.evaluate", "goals.evaluate", "goals.evaluate", "goals.evaluate"]);
        let volumes: Vec<f64> = port.sent[1..].iter().map(|(_, p)| volume(&p["bodies"][0])).collect();
        assert!(volumes.windows(2).all(|w| w[1] > w[0]), "each point is its own rebuild: {volumes:?}");
        assert_eq!(port.sent[2].1["expression"], "5 mm");
        let notes: Vec<&str> = port.notes.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(notes, ["goals.point", "goals.point", "goals.point", "goals.point", "goals.end"]);
        assert_eq!(sw.rows.len(), 4);
        let end = sw.end.clone().unwrap();
        assert_eq!((end.status, end.best.map(|b| b.index)), (gw::EndStatus::Done, Some(1)), "t = 5 mm is nearest the limit");
        // The user's design is exactly as it was.
        assert_eq!((mark(&real), real.doc.param("t").map(|p| p.expr.clone())), before);
        assert_eq!(sw.apply_best(), Ok(("t".to_owned(), "5 mm".to_owned())));
    }

    #[test]
    fn a_point_that_does_not_rebuild_is_a_failed_point_and_three_in_a_row_end_the_run() {
        let real = bracket();
        let mut port = Fake { plan: plan(json!({"values": [4.0, 0.0, 5.0]})), ..Fake::default() };
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        drive(&mut sw, &mut port, &real);
        assert_eq!(sw.rows.len(), 3);
        assert!(sw.rows[0].ok() && !sw.rows[1].ok() && sw.rows[2].ok(), "{:?}", sw.rows);
        assert!(sw.rows[1].failure.as_deref().is_some_and(|f| !f.is_empty()));
        assert_eq!(methods(&port).iter().filter(|m| **m == "goals.evaluate").count(), 2, "the failed point was never sent");
        assert_eq!(sw.end.as_ref().unwrap().status, gw::EndStatus::Done);
        let mut port = Fake { plan: plan(json!({"values": [0.0, 0.0, 0.0, 5.0]})), ..Fake::default() };
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        drive(&mut sw, &mut port, &real);
        let end = sw.end.unwrap();
        assert_eq!((sw.rows.len(), end.status), (3, gw::EndStatus::Failed));
        assert!(end.message.unwrap().contains("3 points failed in a row"));
    }

    #[test]
    fn stop_discards_the_point_in_flight_keeps_the_done_ones_and_leaves_the_design() {
        let real = bracket();
        let before = (mark(&real), real.doc.param("t").map(|p| p.expr.clone()));
        let mut port = Fake { plan: plan(json!({"values": [4.0, 5.0, 6.0, 8.0]})), hold_from: Some(2), ..Fake::default() };
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        let until = Instant::now() + Duration::from_secs(120);
        while sw.rows.len() < 2 && Instant::now() < until {
            sw.pump(&mut port, mark(&real));
            std::thread::sleep(Duration::from_millis(2));
        }
        // The third evaluate is out and unanswered: Stop cancels it.
        while port.sent.iter().filter(|(m, _)| m == "goals.evaluate").count() < 3 && Instant::now() < until {
            sw.pump(&mut port, mark(&real));
            std::thread::sleep(Duration::from_millis(2));
        }
        sw.stop(&mut port);
        assert_eq!(port.cancelled.len(), 1);
        let end = sw.end.clone().unwrap();
        assert_eq!((sw.rows.len(), end.status, end.reason), (2, gw::EndStatus::Stopped, gw::StopReason::Stopped));
        assert!(!sw.active());
        sw.pump(&mut port, mark(&real));
        assert_eq!(port.sent.iter().filter(|(m, _)| m == "goals.evaluate").count(), 3, "nothing is sent after Stop");
        assert_eq!((mark(&real), real.doc.param("t").map(|p| p.expr.clone())), before);
    }

    #[test]
    fn a_stopped_rebuild_is_never_read_as_a_result() {
        let real = bracket();
        let trial = real.scratch_with_own_stop();
        trial.stop_token().stop();
        assert!(matches!(build(trial, &real, "t", "6 mm"), Built::Stopped));
        // A stopped rebuild leaves its cancelled result cached for those exact inputs: the same
        // value built again as a plain `build` fails as cancelled, the run's retry rebuilds it.
        let (copy, base) = (real.scratch_with_own_stop(), real.scratch());
        let plain = std::thread::spawn(move || build(copy, &base, "t", "6 mm")).join().unwrap();
        assert!(matches!(&plain, Built::Failed(w) if w.contains("cancelled")), "the kernel's cache still holds the stopped result");
        let (copy, spare, base) = (real.scratch_with_own_stop(), real.scratch_with_own_stop(), real.scratch());
        let again = std::thread::spawn(move || build_with_retry(copy, spare, &base, "t", 6.0, "mm")).join().unwrap();
        assert!(matches!(&again, Built::Bodies(b) if !b.is_empty()), "the same value after a Stop rebuilds");
        // A stop pressed while the worker rebuilds ends the run as stopped, not failed.
        let mut port = Fake { plan: plan(json!({"values": [5.0, 6.0]})), ..Fake::default() };
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        for _ in 0..200 {
            sw.pump(&mut port, mark(&real));
            if matches!(sw.phase, Phase::Building { .. }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        sw.stop(&mut port);
        assert_eq!(sw.end.unwrap().status, gw::EndStatus::Stopped);
    }

    #[test]
    fn editing_the_design_during_a_run_marks_the_results_and_disables_apply_best() {
        let mut real = bracket();
        let mut port = Fake { plan: plan(json!({"values": [4.0, 5.0]})), ..Fake::default() };
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        while sw.rows.is_empty() {
            sw.pump(&mut port, mark(&real));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(sw.stale.is_none());
        real.execute("solid.box", &json!({"length": 5, "width": 5, "height": 5, "corner": [100, 100, 0], "operation": "new"})).unwrap();
        drive(&mut sw, &mut port, &real);
        assert!(sw.stale.as_deref().is_some_and(|s| s.contains("edited")));
        assert_eq!(sw.rows.len(), 2, "the run goes on, on the design as it started");
        assert!(sw.apply_best().unwrap_err().contains("edited"));
    }

    #[test]
    fn a_goal_is_met_by_its_relation() {
        let goal = |relation, target| gw::Goal {
            id: "g1".into(),
            output: gw::Output::Mass,
            relation,
            target,
            unit: "kg".into(),
            tolerance_pct: None,
            abs_tolerance: None,
        };
        assert!(satisfied(&goal(gw::Relation::Less, 10.0), 9.9) && !satisfied(&goal(gw::Relation::Less, 10.0), 10.0));
        assert!(satisfied(&goal(gw::Relation::Greater, 10.0), 10.1) && !satisfied(&goal(gw::Relation::Greater, 10.0), 9.0));
        assert!(satisfied(&goal(gw::Relation::Equal, 100.0), 101.5) && !satisfied(&goal(gw::Relation::Equal, 100.0), 103.0));
        assert!(satisfied(&gw::Goal { abs_tolerance: Some(0.5), ..goal(gw::Relation::Equal, 0.0) }, 0.4), "target 0 uses the absolute floor");
        assert_eq!(expression(2.5, "mm"), "2.5 mm");
        assert_eq!(expression(3.0, ""), "3");
    }

    fn seek_plan(lo: f64, hi: f64, target: f64) -> Value {
        let mut p = plan(json!({"seek": {"goal": "g1", "lo": lo, "hi": hi, "max_evals": 12, "tolerance_pct": 1.0}}));
        p["goals"][0]["target"] = json!(target);
        p
    }

    fn run(plan: Value) -> (Sweep, Fake, Session) {
        let real = bracket();
        let mut port = Fake::new(plan);
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        drive(&mut sw, &mut port, &real);
        (sw, port, real)
    }

    #[test]
    fn a_seek_finds_the_boundary_in_few_evaluations_and_applies_it_as_one_change() {
        // The part's volume is 4400 t - 40 t^2 (mm3): 22000 mm3 is met at t = 5.19.
        let (sw, port, real) = run(seek_plan(4.0, 12.0, 22000.0));
        let end = sw.end.clone().unwrap();
        assert_eq!((end.status, end.reason), (gw::EndStatus::Done, gw::StopReason::Tolerance), "{:?}", end.message);
        assert!(sw.rows.len() <= 12 && sw.rows.len() >= 3, "{} evaluations", sw.rows.len());
        // Both ends first, then secant or bisection steps; the table says which.
        let steps: Vec<_> = sw.rows.iter().map(|r| r.step).collect();
        assert_eq!(&steps[..2], [gw::Step::End, gw::Step::End]);
        assert!(steps[2..].iter().all(|s| matches!(s, gw::Step::Secant | gw::Step::Bisection)), "{steps:?}");
        assert_eq!(port.sent.iter().filter(|(m, _)| m == "goals.evaluate").count(), sw.rows.len());
        let best = sw.best().unwrap();
        assert!(best.values["g1"] < 22000.0 && best.value > 5.0 && best.value < 5.2, "{best:?}");
        assert_eq!(end.best.as_ref().map(|b| b.value), Some(best.value));
        let (name, expr) = sw.apply_best().unwrap();
        assert_eq!(name, "t");
        assert!(expr.ends_with(" mm"), "{expr}");
        // The design is as it was until Apply best is pressed.
        assert_eq!(real.doc.param("t").map(|p| p.expr.clone()).as_deref(), Some("8 mm"));
    }

    #[test]
    fn a_seek_that_cannot_reach_its_goal_says_so_and_offers_nothing_to_apply() {
        // 10000 mm3 is below the part's volume at both ends (16960 at t = 4): not reachable.
        let (sw, _, _) = run(seek_plan(4.0, 12.0, 10000.0));
        let end = sw.end.clone().unwrap();
        assert_eq!(end.status, gw::EndStatus::Done);
        assert_eq!(sw.rows.len(), 2, "only the two ends were solved");
        assert!(sw.outcome.as_ref().is_some_and(|o| o.verdict == seek::Verdict::NotReachable));
        assert!(sw.apply_best().unwrap_err().contains("reach"), "{:?}", sw.apply_best());
        // Both ends meeting the goal: satisfied over the whole range, the `prefer` end is the answer.
        let (sw, _, _) = run(seek_plan(4.0, 5.0, 22000.0));
        assert!(sw.outcome.as_ref().is_some_and(|o| o.verdict == seek::Verdict::WholeRange));
        assert_eq!(sw.rows.len(), 2);
        assert_eq!(sw.apply_best(), Ok(("t".to_owned(), "4 mm".to_owned())));
    }

    #[test]
    fn a_point_that_fails_ends_a_seek_with_that_point_as_the_reason() {
        // t = 0 does not rebuild: the first evaluation, the low end.
        let (sw, port, _) = run(seek_plan(0.0, 12.0, 22000.0));
        let end = sw.end.clone().unwrap();
        assert_eq!((end.status, end.reason), (gw::EndStatus::Failed, gw::StopReason::Failed));
        assert!(end.message.as_deref().is_some_and(|m| m.contains("t = 0 mm failed")), "{:?}", end.message);
        assert_eq!((sw.rows.len(), port.sent.iter().filter(|(m, _)| m == "goals.evaluate").count()), (1, 0));
        assert!(sw.apply_best().is_err());
    }

    #[test]
    fn stop_ends_a_seek_midway_and_a_noisy_flow_seek_clamps_its_tolerance_to_a_cell() {
        let real = bracket();
        let mut port = Fake { plan: seek_plan(4.0, 12.0, 22000.0), hold_from: Some(2), ..Fake::default() };
        let mut sw = Sweep::start("field", "g-1", real.scratch(), mark(&real), &mut port);
        let until = Instant::now() + Duration::from_secs(120);
        while port.sent.iter().filter(|(m, _)| m == "goals.evaluate").count() < 3 && Instant::now() < until {
            sw.pump(&mut port, mark(&real));
            std::thread::sleep(Duration::from_millis(2));
        }
        sw.stop(&mut port);
        let end = sw.end.clone().unwrap();
        assert_eq!((sw.rows.len(), end.status, end.reason), (2, gw::EndStatus::Stopped, gw::StopReason::Stopped));
        assert_eq!(port.cancelled.len(), 1);
        // Flow: the grid is fixed for the run, so the bracket is never narrowed below one cell.
        let mut flow = seek_plan(4.0, 12.0, 22000.0);
        flow["analysis"] = json!("flow");
        flow["cell_mm"] = json!(3.0);
        let (sw, _, _) = run(flow);
        let widths: Vec<f64> = sw.rows.iter().map(|r| r.value).collect();
        assert!(sw.rows.len() <= 6, "a 3 mm cell on an 8 mm range stops the search early: {widths:?}");
        assert_eq!(sw.end.unwrap().status, gw::EndStatus::Done);
    }
}
