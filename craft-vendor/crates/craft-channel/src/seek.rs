//! The goal seek: find the parameter value where a goal meets its target. Pure and
//! dependency-free (no I/O, no clock, no randomness), so a host, the fake host and an add-in's
//! tests all run the same algorithm.
//!
//! The caller drives it: ask [`Seek::next`] what to evaluate, evaluate it (a rebuild and a solve,
//! possibly on another thread), give the number back with [`Seek::report`], and repeat until
//! `next` returns [`Next::Done`]. [`run`] does that loop for a plain function.
//!
//! With `f(v) = goal(v) - target`:
//! - both ends of `[lo, hi]` are evaluated first;
//! - a `<` or `>` goal that both ends satisfy returns the `prefer` end ([`Verdict::WholeRange`]);
//! - one that neither satisfies returns the end nearer the target ([`Verdict::NotReachable`]);
//! - otherwise Illinois regula falsi on the bracket, with a bisection step whenever the secant
//!   lands within 5 % of the bracket width from an end or the bracket did not halve over the last
//!   two evaluations, so it is never much worse than bisection;
//! - for `<` and `>` the answer is the satisfying end of the final bracket, the point nearest the
//!   boundary; for `=` it is the probe nearest the target.
//!
//! Tolerance is `max(tolerance_pct / 100 * |target|, abs_tolerance)`: with a target of 0 only the
//! absolute part is left, so a seek to 0 needs `abs_tolerance` (or ends on the bracket).
//! Noisy goals (LBM) can make the secant chase noise; `parameter_tol` and `max_evals` bound that.

use crate::goals::{DEFAULT_MAX_EVALS, MAX_EVALS_CAP, Plan, Prefer, Relation, SeekSpec, Step, StopReason};

/// Share of the bracket width within which a secant guess counts as "at an end".
const NEAR_END: f64 = 0.05;
/// Smallest bracket, as a share of the range, that is still worth splitting.
const MIN_WIDTH: f64 = 1e-9;

#[derive(Debug, Clone, PartialEq)]
pub struct SeekParams {
    pub relation: Relation,
    pub target: f64,
    pub lo: f64,
    pub hi: f64,
    pub prefer: Prefer,
    /// Including both ends; 2 to 30.
    pub max_evals: u32,
    pub tolerance_pct: f64,
    pub abs_tolerance: f64,
    /// Stop when the bracket is this narrow (parameter units).
    pub parameter_tol: f64,
}

impl SeekParams {
    /// From a checked plan: the seek names its goal; defaults are 12 evaluations, `prefer` min,
    /// 2 % tolerance for stress and 3 % for flow, no absolute floor.
    pub fn from_plan(plan: &Plan) -> Result<Self, String> {
        plan.check()?;
        let crate::goals::Mode::Seek(s) = &plan.mode else { return Err("the plan is not a seek".into()) };
        let goal = plan.goals.iter().find(|g| g.id == s.goal).ok_or_else(|| format!("seek: goal `{}` is not in the plan", s.goal))?;
        let default_pct = match plan.analysis {
            crate::goals::Analysis::Stress => 2.0,
            crate::goals::Analysis::Flow => 3.0,
        };
        Self::new(
            goal.relation,
            goal.target,
            s,
            s.tolerance_pct.or(goal.tolerance_pct).unwrap_or(default_pct),
            s.abs_tolerance.or(goal.abs_tolerance).unwrap_or(0.0),
        )
    }

    fn new(relation: Relation, target: f64, s: &SeekSpec, tolerance_pct: f64, abs_tolerance: f64) -> Result<Self, String> {
        let p = Self {
            relation,
            target,
            lo: s.lo,
            hi: s.hi,
            prefer: s.prefer.unwrap_or(Prefer::Min),
            max_evals: s.max_evals.unwrap_or(DEFAULT_MAX_EVALS),
            tolerance_pct,
            abs_tolerance,
            parameter_tol: s.parameter_tol.unwrap_or(0.0),
        };
        p.check()?;
        Ok(p)
    }

    pub fn check(&self) -> Result<(), String> {
        let finite = [self.target, self.lo, self.hi, self.tolerance_pct, self.abs_tolerance, self.parameter_tol].iter().all(|v| v.is_finite());
        if !finite || self.lo >= self.hi {
            return Err("seek: needs finite numbers and lo < hi".into());
        }
        if self.tolerance_pct < 0.0 || self.abs_tolerance < 0.0 || self.parameter_tol < 0.0 {
            return Err("seek: tolerances cannot be negative".into());
        }
        if !(2..=MAX_EVALS_CAP).contains(&self.max_evals) {
            return Err(format!("seek: max_evals must be 2 to {MAX_EVALS_CAP}"));
        }
        Ok(())
    }

    fn tol(&self) -> f64 {
        (self.tolerance_pct / 100.0 * self.target.abs()).max(self.abs_tolerance)
    }
}

/// One evaluated point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    pub value: f64,
    pub goal: f64,
    /// How `value` was chosen: an end of the range, a secant step or a bisection step.
    pub step: Step,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A value near the target was found (`best`).
    Found,
    /// A `<` or `>` goal met over the whole range; `best` is the `prefer` end.
    WholeRange,
    /// The target is not reachable between lo and hi; `best` is the nearer end.
    NotReachable,
    /// The run ended before an answer (max evaluations, stop, failure): `best` is the best so far.
    Incomplete,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub reason: StopReason,
    pub verdict: Verdict,
    pub best: Option<Probe>,
    /// Every evaluated point, in order.
    pub probes: Vec<Probe>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Evaluate the goal at this parameter value, then call [`Seek::report`].
    Evaluate {
        value: f64,
        step: Step,
    },
    Done(Outcome),
}

/// An end of the bracket: the point, and the residual the secant uses (Illinois halves it).
#[derive(Debug, Clone, Copy)]
struct End {
    value: f64,
    f: f64,
    weight: f64,
}

#[derive(Debug, Clone)]
struct Bracket {
    neg: End,
    pos: End,
    /// Which side the last probe replaced.
    last_neg: Option<bool>,
    /// Width after each evaluation since the bracket exists.
    widths: Vec<f64>,
}

impl Bracket {
    fn width(&self) -> f64 {
        (self.neg.value - self.pos.value).abs()
    }
}

#[derive(Debug, Clone)]
pub struct Seek {
    p: SeekParams,
    probes: Vec<Probe>,
    bracket: Option<Bracket>,
    pending: Option<(f64, Step)>,
    done: Option<Outcome>,
}

impl Seek {
    pub fn new(p: SeekParams) -> Result<Self, String> {
        p.check()?;
        let pending = Some((p.lo, Step::End));
        Ok(Self { p, probes: Vec::new(), bracket: None, pending, done: None })
    }

    pub fn probes(&self) -> &[Probe] {
        &self.probes
    }

    pub fn next(&self) -> Next {
        match (&self.done, self.pending) {
            (Some(o), _) => Next::Done(o.clone()),
            (None, Some((value, step))) => Next::Evaluate { value, step },
            (None, None) => Next::Done(self.finish(StopReason::Failed, Verdict::Incomplete, "no pending evaluation".into())),
        }
    }

    /// The goal's number at the value `next` asked for.
    pub fn report(&mut self, goal: f64) {
        let Some((value, step)) = self.pending.take().filter(|_| self.done.is_none()) else { return };
        if !goal.is_finite() {
            self.fail("the goal value is not a finite number");
            return;
        }
        self.probes.push(Probe { value, goal, step });
        self.advance();
    }

    /// The evaluation at the pending value failed: the seek ends with the best so far.
    pub fn fail(&mut self, message: &str) {
        self.pending = None;
        if self.done.is_none() {
            self.done = Some(self.finish(StopReason::Failed, Verdict::Incomplete, message.to_owned()));
        }
    }

    /// The user stopped the run.
    pub fn stop(&mut self) {
        self.pending = None;
        if self.done.is_none() {
            self.done = Some(self.finish(StopReason::Stopped, Verdict::Incomplete, "stopped".into()));
        }
    }

    fn f(&self, p: &Probe) -> f64 {
        p.goal - self.p.target
    }

    fn satisfied(&self, p: &Probe) -> bool {
        let f = self.f(p);
        match self.p.relation {
            Relation::Less => f < 0.0,
            Relation::Greater => f > 0.0,
            Relation::Equal => f.abs() <= self.p.tol(),
        }
    }

    /// Close enough to stop: within tolerance and (for `<`, `>`) on the satisfying side.
    fn converged(&self, p: &Probe) -> bool {
        self.f(p).abs() <= self.p.tol() && (self.p.relation == Relation::Equal || self.satisfied(p))
    }

    fn finish(&self, reason: StopReason, verdict: Verdict, message: String) -> Outcome {
        Outcome { reason, verdict, best: self.best(), probes: self.probes.clone(), message }
    }

    fn done_with(&mut self, reason: StopReason, verdict: Verdict, best: Option<Probe>, message: String) {
        let mut o = self.finish(reason, verdict, message);
        if best.is_some() {
            o.best = best;
        }
        self.done = Some(o);
    }

    /// Best so far: for `=` the probe nearest the target; for `<` and `>` the satisfying probe
    /// nearest the boundary (the satisfying end of the bracket), else the nearest probe.
    fn best(&self) -> Option<Probe> {
        let nearest = |it: &mut dyn Iterator<Item = &Probe>| it.min_by(|a, b| self.f(a).abs().total_cmp(&self.f(b).abs())).copied();
        if self.p.relation != Relation::Equal {
            if let Some(b) = &self.bracket {
                let end = if self.p.relation == Relation::Less { b.neg } else { b.pos };
                if let Some(p) = self.probes.iter().find(|p| p.value == end.value) {
                    return Some(*p);
                }
            }
            if let Some(p) = nearest(&mut self.probes.iter().filter(|p| self.satisfied(p))) {
                return Some(p);
            }
        }
        nearest(&mut self.probes.iter())
    }

    fn advance(&mut self) {
        let n = self.probes.len();
        let Some(last) = self.probes.last().copied() else { return };
        if n == 1 {
            self.pending = Some((self.p.hi, Step::End));
            return;
        }
        if n == 2 {
            let Some(first) = self.probes.first().copied() else { return };
            let (s0, s1) = (self.satisfied(&first), self.satisfied(&last));
            if self.p.relation != Relation::Equal && s0 && s1 {
                let best = if self.p.prefer == Prefer::Min { first } else { last };
                self.done_with(StopReason::Tolerance, Verdict::WholeRange, Some(best), "satisfied over the whole range".into());
                return;
            }
            if let Some(hit) = [first, last].into_iter().find(|p| self.converged(p)) {
                self.done_with(StopReason::Tolerance, Verdict::Found, Some(hit), "an end of the range meets the target".into());
                return;
            }
            if (self.f(&first) < 0.0) == (self.f(&last) < 0.0) {
                let near = if self.f(&first).abs() <= self.f(&last).abs() { first } else { last };
                let msg = format!("not reachable between {} and {}: the goal is {} and {}", self.p.lo, self.p.hi, first.goal, last.goal);
                self.done_with(StopReason::Bracket, Verdict::NotReachable, Some(near), msg);
                return;
            }
            let end = |p: &Probe| End { value: p.value, f: self.f(p), weight: self.f(p) };
            let (neg, pos) = if self.f(&first) < 0.0 { (end(&first), end(&last)) } else { (end(&last), end(&first)) };
            let b = Bracket { neg, pos, last_neg: None, widths: vec![(self.p.hi - self.p.lo).abs()] };
            self.bracket = Some(b);
        } else {
            let fl = self.f(&last);
            let Some(b) = self.bracket.as_mut() else { return };
            let e = End { value: last.value, f: fl, weight: fl };
            let neg_side = e.f < 0.0;
            // Illinois: the end kept twice running has its residual halved.
            if b.last_neg == Some(neg_side) {
                if neg_side {
                    b.pos.weight *= 0.5;
                } else {
                    b.neg.weight *= 0.5;
                }
            }
            if neg_side {
                b.neg = e;
            } else {
                b.pos = e;
            }
            b.last_neg = Some(neg_side);
            let w = b.width();
            b.widths.push(w);
            if self.converged(&last) {
                let m = if self.p.relation == Relation::Equal { "within tolerance of the target" } else { "meets the target within tolerance" };
                self.done_with(StopReason::Tolerance, Verdict::Found, Some(last), m.into());
                return;
            }
        }
        if n >= self.p.max_evals as usize {
            self.done_with(StopReason::MaxEvals, Verdict::Incomplete, None, format!("{n} evaluations used"));
            return;
        }
        let Some(b) = self.bracket.as_ref() else { return };
        let width = b.width();
        if width <= self.p.parameter_tol.max(MIN_WIDTH * (self.p.hi - self.p.lo)) {
            self.done_with(StopReason::Bracket, Verdict::Found, None, "the bracket is narrower than the parameter tolerance".into());
            return;
        }
        let (a, c) = if b.neg.value < b.pos.value { (b.neg, b.pos) } else { (b.pos, b.neg) };
        let mid = 0.5 * (a.value + c.value);
        let secant = {
            let d = c.weight - a.weight;
            if d == 0.0 { mid } else { a.value - a.weight * (c.value - a.value) / d }
        };
        let near_end = secant < a.value + NEAR_END * width || secant > c.value - NEAR_END * width;
        let not_halved = b.widths.len().checked_sub(3).and_then(|i| b.widths.get(i)).is_some_and(|older| width > 0.5 * older);
        self.pending = Some(if near_end || not_halved || !secant.is_finite() { (mid, Step::Bisection) } else { (secant, Step::Secant) });
    }
}

/// Runs a seek to the end with `eval` (parameter value -> goal value, or why it failed).
pub fn run(p: SeekParams, mut eval: impl FnMut(f64) -> Result<f64, String>) -> Result<Outcome, String> {
    let mut seek = Seek::new(p)?;
    loop {
        match seek.next() {
            Next::Done(o) => return Ok(o),
            Next::Evaluate { value, .. } => match eval(value) {
                Ok(g) => seek.report(g),
                Err(e) => seek.fail(&e),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(relation: Relation, target: f64, lo: f64, hi: f64) -> SeekParams {
        SeekParams { relation, target, lo, hi, prefer: Prefer::Min, max_evals: 12, tolerance_pct: 2.0, abs_tolerance: 0.0, parameter_tol: 0.0 }
    }

    fn go(p: SeekParams, f: impl Fn(f64) -> f64) -> Outcome {
        run(p, |v| Ok(f(v))).unwrap()
    }

    #[test]
    fn a_less_than_goal_converges_on_the_satisfying_side() {
        let o = go(params(Relation::Less, 50.0, 0.0, 10.0), |v| v * v);
        assert_eq!((o.reason, o.verdict), (StopReason::Tolerance, Verdict::Found));
        let b = o.best.unwrap();
        assert!(b.goal < 50.0 && b.goal >= 49.0, "{b:?}");
        assert!(o.probes.len() <= 12);
        assert_eq!(o.probes[0].step, Step::End);
        assert_eq!(o.probes[1].step, Step::End);
        assert!(o.probes[2..].iter().all(|p| matches!(p.step, Step::Secant | Step::Bisection)));
    }

    #[test]
    fn a_greater_than_goal_converges_on_the_satisfying_side() {
        let o = go(params(Relation::Greater, 20.0, 1.0, 20.0), |v| 100.0 / v);
        assert_eq!(o.verdict, Verdict::Found);
        let b = o.best.unwrap();
        assert!(b.goal > 20.0 && b.goal <= 20.4, "{b:?}");
    }

    #[test]
    fn both_ends_satisfied_returns_the_preferred_end() {
        for (prefer, want) in [(Prefer::Min, 1.0), (Prefer::Max, 10.0)] {
            let o = go(SeekParams { prefer, ..params(Relation::Less, 100.0, 1.0, 10.0) }, |v| v);
            assert_eq!((o.reason, o.verdict, o.probes.len()), (StopReason::Tolerance, Verdict::WholeRange, 2));
            assert_eq!(o.best.unwrap().value, want);
        }
    }

    #[test]
    fn neither_end_satisfied_returns_the_nearer_end_as_not_reachable() {
        let o = go(params(Relation::Greater, 100.0, 1.0, 10.0), |v| v);
        assert_eq!(o.verdict, Verdict::NotReachable);
        assert_eq!(o.best.unwrap().value, 10.0);
        assert!(o.message.contains("not reachable") && o.message.contains('1') && o.message.contains("10"));
        let o = go(params(Relation::Less, 100.0, 1.0, 10.0), |v| v + 200.0);
        assert_eq!((o.verdict, o.best.unwrap().value, o.probes.len()), (Verdict::NotReachable, 1.0, 2));
        let o = go(params(Relation::Equal, 100.0, 1.0, 10.0), |v| v);
        assert_eq!(o.verdict, Verdict::NotReachable);
    }

    #[test]
    fn a_target_of_zero_needs_the_absolute_floor() {
        let p = SeekParams { abs_tolerance: 0.01, ..params(Relation::Equal, 0.0, 0.0, 10.0) };
        let o = go(p, |v| (v - 3.0) * (v + 1.0));
        assert_eq!((o.reason, o.verdict), (StopReason::Tolerance, Verdict::Found));
        assert!(o.best.unwrap().goal.abs() <= 0.01);
        // Without it the tolerance is 0: the seek ends on the bracket instead of hanging.
        let p = SeekParams { parameter_tol: 1e-3, ..params(Relation::Equal, 0.0, 0.0, 10.0) };
        let o = go(p, |v| (v - 3.0) * (v + 1.0) + 1e-3);
        assert!(matches!(o.reason, StopReason::Bracket | StopReason::MaxEvals | StopReason::Tolerance));
        assert!(o.probes.len() <= 12);
    }

    #[test]
    fn an_equal_goal_that_an_end_meets_stops_at_once() {
        let o = go(params(Relation::Equal, 100.0, 100.0, 200.0), |v| v);
        assert_eq!((o.reason, o.probes.len(), o.best.unwrap().value), (StopReason::Tolerance, 2, 100.0));
    }

    #[test]
    fn max_evals_is_honoured_defaulted_and_capped() {
        let p = SeekParams { max_evals: 3, tolerance_pct: 0.0, ..params(Relation::Equal, 50.0, 0.0, 1000.0) };
        let o = go(p, |v| v.powi(3) / 1e7);
        assert_eq!((o.reason, o.verdict, o.probes.len()), (StopReason::MaxEvals, Verdict::Incomplete, 3));
        assert!(o.best.is_some());
        assert!(Seek::new(SeekParams { max_evals: 31, ..params(Relation::Less, 1.0, 0.0, 1.0) }).is_err());
        assert!(Seek::new(SeekParams { max_evals: 1, ..params(Relation::Less, 1.0, 0.0, 1.0) }).is_err());
        assert!(Seek::new(SeekParams { lo: 2.0, hi: 1.0, ..params(Relation::Less, 1.0, 0.0, 1.0) }).is_err());
        let spec: SeekSpec = serde_json::from_str(r#"{"goal":"g","lo":0,"hi":1}"#).unwrap();
        assert_eq!(SeekParams::new(Relation::Less, 1.0, &spec, 2.0, 0.0).unwrap().max_evals, DEFAULT_MAX_EVALS);
        let hard = SeekParams { max_evals: MAX_EVALS_CAP, tolerance_pct: 0.0, ..params(Relation::Equal, 50.0, 0.0, 1000.0) };
        assert!(go(hard, |v| (v - 333.3).signum() * (v - 333.3).abs().sqrt()).probes.len() <= 30);
    }

    #[test]
    fn a_narrow_bracket_stops_the_seek() {
        let p = SeekParams { parameter_tol: 0.5, tolerance_pct: 0.0, ..params(Relation::Less, 50.0, 0.0, 10.0) };
        let o = go(p, |v| v * v);
        assert_eq!(o.reason, StopReason::Bracket);
        let b = o.best.unwrap();
        assert!(b.goal < 50.0, "the answer still satisfies the goal: {b:?}");
    }

    #[test]
    fn stop_and_failure_end_the_seek_with_what_it_has() {
        let mut s = Seek::new(params(Relation::Less, 50.0, 0.0, 10.0)).unwrap();
        s.report(0.0);
        s.report(100.0);
        assert!(matches!(s.next(), Next::Evaluate { .. }));
        s.stop();
        let Next::Done(o) = s.next() else { panic!() };
        assert_eq!((o.reason, o.verdict, o.probes.len()), (StopReason::Stopped, Verdict::Incomplete, 2));
        assert_eq!(o.best.unwrap().value, 0.0);
        s.report(1.0);
        assert_eq!(s.probes().len(), 2, "a late report after the end is ignored");
        let o = run(params(Relation::Less, 50.0, 0.0, 10.0), |_| Err("feature Fillet1 failed".into())).unwrap();
        assert_eq!((o.reason, o.best, o.probes.len()), (StopReason::Failed, None, 0));
        assert!(o.message.contains("Fillet1"));
        let mut calls = 0;
        let o = run(params(Relation::Less, 50.0, 0.0, 10.0), |v| {
            calls += 1;
            if calls == 3 { Err("boom".into()) } else { Ok(v * v) }
        })
        .unwrap();
        assert_eq!((o.reason, o.probes.len()), (StopReason::Failed, 2));
        let o = run(params(Relation::Less, 50.0, 0.0, 10.0), |_| Ok(f64::NAN)).unwrap();
        assert_eq!(o.reason, StopReason::Failed);
    }

    #[test]
    fn a_steep_goal_gets_bisection_steps_and_still_converges() {
        // The secant crawls on this one; the guards must turn it into bisection.
        let o = go(SeekParams { max_evals: 30, ..params(Relation::Less, 1.0, 0.0, 100.0) }, |v| (v / 10.0).exp() / 5000.0 * 2.0f64.powf(v / 20.0));
        assert!(o.probes.iter().any(|p| p.step == Step::Bisection), "{:?}", o.probes);
        assert!(o.probes.iter().any(|p| p.step == Step::Secant), "{:?}", o.probes);
        assert_eq!(o.verdict, Verdict::Found);
        assert!(o.best.unwrap().goal < 1.0);
    }

    #[test]
    fn it_is_never_much_worse_than_bisection() {
        let f = |v: f64| v.powi(5) + v;
        let o = go(SeekParams { max_evals: 30, tolerance_pct: 0.5, ..params(Relation::Less, 1000.0, 0.0, 10.0) }, f);
        assert_eq!(o.verdict, Verdict::Found);
        // Bisection needs log2(range / needed width) evaluations; allow twice that.
        let mut lo = 0.0;
        let mut hi = 10.0;
        let mut bisect = 2;
        while f(0.5 * (lo + hi)) < 995.0 || f(0.5 * (lo + hi)) >= 1000.0 {
            let m = 0.5 * (lo + hi);
            if f(m) < 1000.0 {
                lo = m
            } else {
                hi = m
            }
            bisect += 1;
        }
        assert!(o.probes.len() <= 2 * bisect, "{} vs bisection {bisect}", o.probes.len());
    }

    #[test]
    fn a_noisy_goal_ends_within_the_budget_and_returns_a_satisfying_point() {
        for phase in 0..20 {
            let noise = move |v: f64| 1.0 + 0.01 * (1000.0 * v + f64::from(phase)).sin();
            let p = SeekParams { max_evals: 14, parameter_tol: 0.02, tolerance_pct: 3.0, ..params(Relation::Less, 100.0, 4.0, 20.0) };
            let o = go(p, move |v| 1600.0 / (v * v) * 4.0 * noise(v));
            assert!(o.probes.len() <= 14, "phase {phase}");
            let b = o.best.unwrap();
            assert!(b.goal < 100.0, "phase {phase}: {b:?}");
            assert!(o.probes.iter().all(|p| (4.0..=20.0).contains(&p.value)));
        }
    }

    #[test]
    fn plans_become_seek_params() {
        let plan: Plan = serde_json::from_value(serde_json::json!({"run": "g", "analysis": "flow", "parameter": "d", "unit": "mm",
            "mode": {"seek": {"goal": "g1", "lo": 20, "hi": 40, "prefer": "max"}},
            "goals": [{"id": "g1", "output": "pressure_drop", "relation": "<", "target": 50, "unit": "Pa"}]}))
        .unwrap();
        let p = SeekParams::from_plan(&plan).unwrap();
        assert_eq!((p.prefer, p.max_evals, p.tolerance_pct, p.relation), (Prefer::Max, 12, 3.0, Relation::Less));
        let mut other = plan;
        other.mode = crate::goals::Mode::Values(vec![1.0]);
        assert!(SeekParams::from_plan(&other).is_err());
    }
}
