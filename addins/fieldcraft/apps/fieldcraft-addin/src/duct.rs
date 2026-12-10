//! The quick duct check: air through a closed fluid body, entering at one end face and leaving at
//! the other, solved by FieldCraft's lattice Boltzmann solver.
//!
//! The body is the fluid: its inside is the air, and everything around it is wall. The lattice
//! box is the body's extent along the flow (the two end faces are the box's inlet and outlet
//! faces) and the body's cross-section with a margin of wall. The inlet is a uniform velocity,
//! the outlet holds the gauge pressure at zero.
//!
//! The pressure drop is FieldCraft's own definition (`results.fluid.measure`, `from` and `to`):
//! the area-mean static gauge pressure on the inlet face minus the one on the outlet face, each
//! over the fluid cells of the open boundary layer. The mass flow is the nonnegative outflow of
//! the outlet face at the fluid's reference density. Both are read five times over the last fifth
//! of the run and averaged, like the airflow goals.
//!
//! A look, not a certified result: the stream starts at rest, runs for a few passes of the duct
//! (and a few diffusion times of its cross-section), with a large-eddy model (Vreman) that is
//! silent in laminar flow.

use craft_addin::craft_channel::design::Body;
use craft_addin::craft_channel::message::Failure;
use craft_addin::refuse;
use fieldcraft_lbm::backend::{Backend, Choice, Fields};
use fieldcraft_lbm::{Flow, Limits, Obstacle, Setup};
use fieldcraft_model::{
    BoxFaces, Collision, FaceCondition, Fluid, FluidDomain, HrrSigma, Material, Model, Outflow, Procedure, Profile, Step, Turbulence, WallTreatment,
};

use crate::field;
use crate::flow::{Fixed, RESOLUTION, lattice};
use crate::streamlines::Kept;
use fieldcraft_render::flow::CellGrid;

/// Air at 20 degrees C.
const AIR_DENSITY: f64 = 1.204;
const MAX_CELLS: u64 = 8_000_000;
/// Passes of the duct's length the run takes, and diffusion times of its cross-section.
const PASSES: f64 = 3.0;
const DIFFUSIONS: f64 = 3.0;
/// Reads of the last fifth of the run.
const TAIL_SAMPLES: usize = 5;
/// The fastest the inlet goes (m/s): beyond it air is not nearly incompressible.
pub const MAX_SPEED: f64 = 100.0;
pub const MIN_SPEED: f64 = 0.001;

#[derive(Clone)]
pub struct Study {
    /// The faces (persistent names) air enters through, and leaves through.
    pub inlet: Vec<String>,
    pub outlet: Vec<String>,
    /// The mean speed of the air at the inlet, m/s.
    pub speed: f64,
    pub resolution: usize,
    /// A goals run fixes the grid at its first point (see [`crate::flow::Study::fixed`]).
    pub fixed: Option<Fixed>,
    /// A goals run's cell spacing (m), from its plan, for the first point's grid.
    pub cell: Option<f64>,
    /// Cross-section the first point's grid leaves to grow, each side, as a fraction of the
    /// duct's size: a run that changes the diameter needs room for the widest point.
    pub room: f64,
    pub backend: Choice,
}

impl Default for Study {
    fn default() -> Self {
        Study { inlet: Vec::new(), outlet: Vec::new(), speed: 1.0, resolution: 1, fixed: None, cell: None, room: 0.0, backend: Choice::Device }
    }
}

pub struct Solved {
    /// Mean inlet static gauge pressure minus mean outlet static gauge pressure (Pa).
    pub pressure_drop: f64,
    /// The outlet's outflow (kg/s), and the inlet's inflow for the conservation check.
    pub mass_flow: f64,
    pub inlet_mass_flow: f64,
    pub inlet_pressure: f64,
    pub outlet_pressure: f64,
    /// The fastest air anywhere in the duct (m/s).
    pub max_velocity: f64,
    pub reynolds: f64,
    pub fixed: Fixed,
    pub cells: u64,
    pub steps: u64,
    pub backend: String,
    pub warnings: Vec<String>,
    pub seconds: f64,
    /// The velocity and pressure over the whole grid, for streamlines seeded at the inlet.
    pub kept: Kept,
    /// Per host position: the pressure against the outlet's, over the inlet's dynamic pressure,
    /// and the speed, read at the wall.
    pub pressure: Vec<Option<f32>>,
    pub speed: Vec<Option<f32>>,
}

fn lbm_error(e: fieldcraft_lbm::Error) -> Failure {
    refuse("fieldcraft.duct.solver", &format!("FieldCraft could not run the duct flow: {e}"), "")
}

fn setup_error(e: impl std::fmt::Display) -> Failure {
    refuse("fieldcraft.duct.model", &format!("The duct flow cannot be set up: {e}"), "")
}

/// Where the air enters and leaves.
struct Ends {
    axis: usize,
    /// The flow runs toward the high end of `axis`.
    forward: bool,
}

/// The faces `names` mean on `body`, or `fieldcraft.duct.face_missing` naming the first gone.
fn resolve(body: &Body, names: &[String], what: &str) -> Result<Vec<u32>, Failure> {
    names
        .iter()
        .map(|n| {
            (0..body.faces.len() as u32).find(|&i| crate::stress::face_name(body, i) == *n).ok_or_else(|| {
                refuse("fieldcraft.duct.face_missing", &format!("The {what} face {n} is not on {} any more: pick the {what} again.", body.name), what)
            })
        })
        .collect()
}

/// The axis and coordinate of the plane the faces `faces` all lie in, or why they do not.
fn plane_of(body: &Body, positions: &[[f64; 3]], faces: &[u32], what: &str, size: f64) -> Result<(usize, f64), Failure> {
    let tol = 1e-6 * size.max(1e-9);
    let flat = |why: &str| refuse("fieldcraft.duct.end_not_flat", &format!("The {what} must be flat faces square to the duct's axis: {why}."), what);
    let mut found: Option<(usize, f64)> = None;
    for &f in faces {
        let normal = body.faces.get(f as usize).and_then(|face| face.plane_normal).ok_or_else(|| flat("a picked face is curved"))?;
        let axis = (0..3).find(|&a| normal[a].abs() > 0.999).ok_or_else(|| flat("a picked face is not square to an axis"))?;
        let mut at: Option<f64> = None;
        for (t, tri) in body.tri_face.iter().zip(body.triangles.as_chunks::<3>().0) {
            if *t != f {
                continue;
            }
            for v in tri {
                let c = positions.get(*v as usize).map_or(f64::NAN, |p| p[axis]);
                match at {
                    None => at = Some(c),
                    Some(a) if (a - c).abs() <= tol => {}
                    Some(_) => return Err(flat("a picked face is not flat")),
                }
            }
        }
        let at = at.ok_or_else(|| flat("a picked face has no triangles"))?;
        match found {
            None => found = Some((axis, at)),
            Some((a, c)) if a == axis && (c - at).abs() <= tol => {}
            Some(_) => return Err(flat("the picked faces are not in one plane")),
        }
    }
    found.ok_or_else(|| refuse("fieldcraft.duct.no_ends", &format!("Pick the {what} first."), what))
}

fn ends(body: &Body, positions: &[[f64; 3]], study: &Study, lo: [f64; 3], hi: [f64; 3], size: f64) -> Result<Ends, Failure> {
    if study.inlet.is_empty() {
        return Err(refuse(
            "fieldcraft.duct.no_inlet",
            "Nothing is the inlet: select the end face air enters through and press Use selected faces.",
            "inlet",
        ));
    }
    if study.outlet.is_empty() {
        return Err(refuse(
            "fieldcraft.duct.no_outlet",
            "Nothing is the outlet: select the end face air leaves through and press Use selected faces.",
            "outlet",
        ));
    }
    let inlet = resolve(body, &study.inlet, "inlet")?;
    let outlet = resolve(body, &study.outlet, "outlet")?;
    if inlet.iter().any(|f| outlet.contains(f)) {
        return Err(refuse("fieldcraft.duct.same_face", "A face is both the inlet and the outlet: pick them again.", "inlet"));
    }
    let (a_in, c_in) = plane_of(body, positions, &inlet, "inlet", size)?;
    let (a_out, c_out) = plane_of(body, positions, &outlet, "outlet", size)?;
    if a_in != a_out {
        return Err(refuse(
            "fieldcraft.duct.not_opposite",
            "The inlet and outlet must be the two opposite end faces of a duct: the quick check takes a duct that enters and leaves along one axis.",
            "outlet",
        ));
    }
    let tol = 1e-6 * size.max(1e-9);
    let at_lo = |c: f64| (c - lo[a_in]).abs() <= tol;
    let at_hi = |c: f64| (c - hi[a_in]).abs() <= tol;
    let forward = if at_lo(c_in) && at_hi(c_out) {
        true
    } else if at_hi(c_in) && at_lo(c_out) {
        false
    } else {
        return Err(refuse(
            "fieldcraft.duct.not_opposite",
            "The inlet and outlet must be the two opposite end faces of the duct, at the two ends of its length.",
            "outlet",
        ));
    };
    Ok(Ends { axis: a_in, forward })
}

/// The box and spacing of a duct of extent `lo`..`hi` flowing along `axis`. The box is the duct's
/// length (a whole number of cells, the spacing nudged to fit) and its cross-section with a margin
/// of wall; `room` of the cross size more each side.
fn frame(lo: [f64; 3], hi: [f64; 3], axis: usize, cross: f64, study: &Study) -> (Fixed, Vec<String>) {
    let length = hi[axis] - lo[axis];
    let mut dx = study.cell.filter(|c| *c > 0.0).unwrap_or(cross / RESOLUTION.get(study.resolution).map_or(32.0, |r| r.2));
    let room = (study.room * cross).max(0.0);
    let counts = |dx: f64| -> [u64; 3] {
        std::array::from_fn(|a| if a == axis { (length / dx).round().max(4.0) as u64 } else { ((hi[a] - lo[a] + 2.0 * room) / dx).ceil() as u64 + 4 })
    };
    let mut warnings = Vec::new();
    let wanted = dx;
    while counts(dx).iter().product::<u64>() > MAX_CELLS {
        dx *= 1.1;
    }
    if dx > wanted * 1.001 {
        warnings.push(format!(
            "the grid was coarsened to {:.0} cells across the duct to stay within {} million cells",
            cross / dx,
            MAX_CELLS / 1_000_000
        ));
    }
    let n = counts(dx);
    // The spacing that makes the length a whole number of cells: the end faces are the box's.
    let dx = length / n[axis] as f64;
    let n = counts(dx);
    let (mut min, mut max) = ([0.0; 3], [0.0; 3]);
    for a in 0..3 {
        if a == axis {
            min[a] = lo[a];
            max[a] = lo[a] + n[a] as f64 * dx;
        } else {
            let centre = 0.5 * (lo[a] + hi[a]);
            min[a] = centre - 0.5 * n[a] as f64 * dx;
            max[a] = centre + 0.5 * n[a] as f64 * dx;
        }
    }
    (Fixed { dx, min, max }, warnings)
}

/// What a plan needs of the run's grid before any solve: the spacing (mm) the first point would
/// use.
pub fn preview(body: &Body, study: &Study) -> Result<f64, Failure> {
    let positions = field::positions_si(body);
    let (lo, hi) = field::bounds(&positions);
    let size = (0..3).map(|a| hi[a] - lo[a]).fold(0.0_f64, f64::max);
    if !(size > 0.0) {
        return Err(refuse("fieldcraft.duct.empty", "The body has no size.", "body"));
    }
    check_speed(study.speed)?;
    let e = ends(body, &positions, study, lo, hi, size)?;
    let cross = (0..3).filter(|a| *a != e.axis).map(|a| hi[a] - lo[a]).fold(0.0_f64, f64::max);
    let fixed = match &study.fixed {
        Some(f) => f.clone(),
        None => frame(lo, hi, e.axis, cross, study).0,
    };
    Ok(fieldcraft_model::units::to_geometry_length(fixed.dx))
}

fn check_speed(speed: f64) -> Result<(), Failure> {
    if !(MIN_SPEED..=MAX_SPEED).contains(&speed) {
        return Err(refuse(
            "fieldcraft.duct.speed",
            &format!("The inlet speed is {MIN_SPEED} to {MAX_SPEED} m/s here: beyond that air is not nearly incompressible."),
            "speed",
        ));
    }
    Ok(())
}

/// The wall around the duct as one obstacle: a box a little bigger than the lattice box with the
/// duct's body cut out of it (its surface turned inside out), so the air is the body's inside.
fn wall_surface(body: &Body, positions: &[[f64; 3]], tris: &[[u32; 3]], grid: &Fixed) -> Result<fieldcraft_mesh::surface::BoundarySurface, Failure> {
    let mut points: Vec<[f64; 3]> = positions.to_vec();
    let mut triangles: Vec<[u32; 3]> = tris.iter().map(|t| [t[0], t[2], t[1]]).collect();
    let mut tags: Vec<u32> = body.tri_face.clone();
    let tag = body.faces.len() as u32;
    let pad = 2.0 * grid.dx;
    let (lo, hi) = (grid.min.map(|c| c - pad), grid.max.map(|c| c + pad));
    let base = points.len() as u32;
    for corner in 0..8usize {
        points.push(std::array::from_fn(|a| if corner >> a & 1 == 0 { lo[a] } else { hi[a] }));
    }
    let centre: [f64; 3] = std::array::from_fn(|a| 0.5 * (lo[a] + hi[a]));
    let at = |p: &[f64; 3], i: u32| points.get(i as usize).copied().unwrap_or(*p);
    let mut sides: Vec<[u32; 3]> = Vec::new();
    for axis in 0..3 {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        for high in [0usize, 1] {
            let corner = |du: usize, dv: usize| base + (high << axis | du << u | dv << v) as u32;
            sides.push([corner(0, 0), corner(1, 0), corner(1, 1)]);
            sides.push([corner(0, 0), corner(1, 1), corner(0, 1)]);
        }
    }
    for mut t in sides {
        let [a, b, c] = t.map(|i| at(&centre, i));
        let (e1, e2) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
        let m: [f64; 3] = std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0 - centre[k]);
        if n[0] * m[0] + n[1] * m[1] + n[2] * m[2] < 0.0 {
            t.swap(1, 2);
        }
        triangles.push(t);
        tags.push(tag);
    }
    fieldcraft_fcm_step::surface(body.name.as_str(), &points, &triangles, &tags, field::weld_si())
        .map_err(|e| refuse("fieldcraft.duct.surface", &format!("The duct's surface is not closed: {e}"), "body"))
}

/// One look at the duct: the open faces' means and flows and the fastest air.
struct Reading {
    inlet_pressure: f64,
    outlet_pressure: f64,
    inlet_mass: f64,
    outlet_mass: f64,
    max_velocity: f64,
}

struct Faces {
    axis: usize,
    forward: bool,
    dx: f64,
}

impl Faces {
    /// The area-mean pressure (Pa) and the nonnegative mass flow (kg/s) through the box's layer at
    /// the inlet (`inlet`) or the outlet: the flow into the box at the inlet, out of it at the
    /// outlet. `None` without a fluid cell on the layer.
    fn layer(&self, setup: &Setup, backend: &dyn Backend, fields: &Fields, inlet: bool) -> Option<(f64, f64)> {
        let grid = &setup.grid;
        let (axis, vs) = (self.axis, setup.velocity_scale());
        let high = inlet != self.forward;
        let layer = if high { grid.cells[axis] - 1 } else { 0 };
        // The face's outward normal along the axis.
        let out = if high { 1.0 } else { -1.0 };
        let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
        let (mut cells, mut pressure, mut flow) = (0usize, 0.0, 0.0);
        for j in 0..grid.cells[b] {
            for i in 0..grid.cells[a] {
                let mut ijk = [0; 3];
                ijk[axis] = layer;
                ijk[a] = i;
                ijk[b] = j;
                let c = grid.index(ijk);
                if !backend.is_fluid(c) {
                    continue;
                }
                let (Some(rho), Some(u)) = (fields.density.get(c), fields.velocity.get(c)) else { continue };
                cells += 1;
                pressure += setup.gauge_pressure(*rho);
                // The face cell's flow through the face, out of the box positive.
                let q = out * u[axis] * vs;
                flow += if inlet { (-q).max(0.0) } else { q.max(0.0) };
            }
        }
        (cells > 0).then(|| (pressure / cells as f64, AIR_DENSITY * flow * self.dx * self.dx))
    }

    fn read(&self, setup: &Setup, backend: &dyn Backend, fields: &Fields) -> Option<Reading> {
        let (inlet_pressure, inlet_mass) = self.layer(setup, backend, fields, true)?;
        let (outlet_pressure, outlet_mass) = self.layer(setup, backend, fields, false)?;
        let vs = setup.velocity_scale();
        let max_velocity = (0..setup.grid.len())
            .filter(|&c| backend.is_fluid(c))
            .filter_map(|c| fields.velocity.get(c))
            .map(|u| (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt() * vs)
            .fold(0.0_f64, f64::max);
        Some(Reading { inlet_pressure, outlet_pressure, inlet_mass, outlet_mass, max_velocity })
    }
}

pub fn solve(body: &Body, study: &Study, cancelled: &dyn Fn() -> bool, on_progress: &mut dyn FnMut(f64, &str)) -> Result<Solved, Failure> {
    let started = std::time::Instant::now();
    check_speed(study.speed)?;
    let positions = field::positions_si(body);
    let normals = field::normals(body);
    let tris = field::triangles(body);
    let (lo, hi) = field::bounds(&positions);
    let size = (0..3).map(|a| hi[a] - lo[a]).fold(0.0_f64, f64::max);
    if !(size > 0.0) {
        return Err(refuse("fieldcraft.duct.empty", "The body has no size.", "body"));
    }
    let e = ends(body, &positions, study, lo, hi, size)?;
    let (axis, sign) = (e.axis, if e.forward { 1.0 } else { -1.0 });
    let length = hi[axis] - lo[axis];
    let cross = (0..3).filter(|a| *a != axis).map(|a| hi[a] - lo[a]).fold(0.0_f64, f64::max);
    let (grid_box, mut warnings) = match &study.fixed {
        Some(f) => {
            let n = ((f.max[axis] - f.min[axis]) / f.dx).round();
            // The inlet and outlet layers' centres must lie in the duct: its length is the box's
            // within half a cell.
            let fits_cross = (0..3).filter(|a| *a != axis).all(|a| lo[a] >= f.min[a] + 1.5 * f.dx && hi[a] <= f.max[a] - 1.5 * f.dx);
            if !fits_cross || (length - n * f.dx).abs() > 0.5 * f.dx || (lo[axis] - f.min[axis]).abs() > 0.5 * f.dx {
                return Err(refuse(
                    "fieldcraft.duct.outgrew",
                    "The duct no longer fits the grid fixed at the start of the run: its cross-section grew past the box, or its length or position changed by more than half a cell.",
                    "parameter",
                ));
            }
            (f.clone(), Vec::new())
        }
        None => frame(lo, hi, axis, cross, study),
    };
    let (dx, min, max) = (grid_box.dx, grid_box.min, grid_box.max);

    let mut faces = BoxFaces::default();
    let inlet =
        FaceCondition::Velocity { velocity: std::array::from_fn(|a| if a == axis { sign * study.speed } else { 0.0 }), profile: Profile::Uniform };
    let outlet = FaceCondition::Pressure { pressure: 0.0, outflow: Outflow::Uniform, sigma: None };
    let (min_face, max_face) = if sign > 0.0 { (inlet, outlet) } else { (outlet, inlet) };
    for a in 0..3 {
        let (fmin, fmax) = match a {
            0 => (&mut faces.x_min, &mut faces.x_max),
            1 => (&mut faces.y_min, &mut faces.y_max),
            _ => (&mut faces.z_min, &mut faces.z_max),
        };
        if a == axis {
            *fmin = min_face;
            *fmax = max_face;
        } else {
            *fmin = FaceCondition::Wall {};
            *fmax = FaceCondition::Wall {};
        }
    }
    let domain = FluidDomain {
        material: "Air".into(),
        min,
        max,
        spacing: dx,
        faces,
        obstacles: vec![body.name.clone()],
        surfaces: vec![],
        initial_velocity: [0.0; 3],
        acceleration: [0.0; 3],
        tolerance: None,
        thermal: None,
        porous: vec![],
        fans: vec![],
        actuator_disks: vec![],
        baffles: vec![],
        free_surface: None,
        layers: Vec::new(),
        refinement: Vec::new(),
    };
    // The lattice keeps its relaxation time above 0.5001 (see `flow::lattice`); the run lasts
    // some passes of the duct and some diffusion times of its cross-section, at the lattice's
    // own viscosity.
    let lat = lattice(study.speed, cross, dx);
    let (dt, nu, reynolds) = (lat.dt, lat.nu, lat.reynolds);
    if lat.clamped {
        warnings.push(format!(
            "the grid cannot resolve air at this Reynolds number ({reynolds:.0}): the check runs at {:.0} (the air taken {:.1} times as viscous); the pressure drop is indicative",
            study.speed * cross / nu,
            nu / lat.nu_air
        ));
    }
    let end_time = (PASSES * length / study.speed).max(DIFFUSIONS * 0.25 * cross * cross / nu);
    let procedure = Procedure::Fluid {
        domain: "Flow".into(),
        end_time: Some(end_time),
        steps: None,
        time_step: Some(dt),
        frames: 1,
        magic: None,
        sigma: Some(HrrSigma::Value(0.99)),
        collision: Some(Collision::Hrr),
        turbulence: Some(Turbulence::Vreman { constant: 0.18, prandtl: 0.9, wall_model: None }),
        steady: None,
        walls: WallTreatment::Interpolated,
        inlet_ramp: Some(0.15 * end_time),
        trace_bulk_one: false,
    };
    let mut model = Model::default();
    let air = Material { density: Some(AIR_DENSITY), fluid: Some(Fluid::Newtonian { viscosity: nu * AIR_DENSITY }), ..Material::default() };
    model.add_material("Air", air).map_err(setup_error)?;
    model.add_fluid_domain("Flow", domain).map_err(setup_error)?;
    model.add_step(Step::new("Run", procedure), None).map_err(setup_error)?;

    on_progress(0.02, "Building the grid");
    let surface = wall_surface(body, &positions, &tris, &grid_box)?;
    let mut names: Vec<String> = (0..body.faces.len() as u32).map(|i| crate::stress::face_name(body, i)).collect();
    names.push("outer wall".into());
    let obstacles = [Obstacle { body: body.name.clone(), surface, faces: names, exact: Vec::new() }];
    let limits = Limits { max_cells: MAX_CELLS * 2, max_steps: 2_000_000, max_cell_updates: 2_000_000_000_000, ..Limits::default() };
    let setup = Setup::new(&model, None, &obstacles, &limits).map_err(lbm_error)?;
    warnings.extend(setup.warnings.iter().cloned());
    let flow = Flow::new(&setup, &obstacles).map_err(lbm_error)?;
    let mut backend = match fieldcraft_lbm::backend::backend(study.backend, flow, &setup) {
        Ok(b) => b,
        Err(err) if study.backend == Choice::Device => {
            return Err(refuse("fieldcraft.duct.no_gpu", &format!("The quick duct check needs a GPU and none could be used: {err}"), ""));
        }
        Err(err) => return Err(lbm_error(err)),
    };
    let total = setup.steps;
    let reader = Faces { axis, forward: e.forward, dx };
    let tail = (total / 5).max(1).min(total);
    let tail_start = total - tail;
    let chunk = (total / 40).max(20);
    let mut done = 0;
    while done < tail_start {
        if cancelled() {
            return Err(craft_addin::stopped());
        }
        let n = chunk.min(tail_start - done);
        backend.advance(n).map_err(lbm_error)?;
        done += n;
        on_progress(0.05 + 0.80 * done as f64 / total as f64, &format!("Duct flow step {done} of {total}"));
    }
    let parts = TAIL_SAMPLES.min(tail as usize).max(1) as u64;
    let mut samples: Vec<Reading> = Vec::new();
    let mut last_fields = None;
    for k in 0..parts {
        if cancelled() {
            return Err(craft_addin::stopped());
        }
        let target = tail_start + tail * (k + 1) / parts;
        backend.advance(target - done).map_err(lbm_error)?;
        done = target;
        on_progress(0.85 + 0.07 * (k + 1) as f64 / parts as f64, &format!("Reading the flow at step {done} of {total}"));
        let fields = backend.fields().map_err(lbm_error)?;
        let Some(reading) = reader.read(&setup, &*backend, &fields) else {
            return Err(refuse(
                "fieldcraft.duct.no_open_area",
                "The inlet or the outlet has no fluid on the grid: the duct is too narrow for it, use a finer grid.",
                "inlet",
            ));
        };
        samples.push(reading);
        last_fields = Some(fields);
    }
    on_progress(0.93, "Reading the flow at the wall");
    let Some(fields) = last_fields else {
        return Err(refuse("fieldcraft.duct.solver", "The flow produced no reading.", ""));
    };
    let mean = |f: fn(&Reading) -> f64| samples.iter().map(f).sum::<f64>() / samples.len() as f64;
    let (inlet_pressure, outlet_pressure) = (mean(|r| r.inlet_pressure), mean(|r| r.outlet_pressure));
    let (mass_flow, inlet_mass_flow, max_velocity) = (mean(|r| r.outlet_mass), mean(|r| r.inlet_mass), mean(|r| r.max_velocity));
    let pressure_drop = mean(|r| r.inlet_pressure - r.outlet_pressure);
    let (vs, grid) = (setup.velocity_scale(), &setup.grid);
    // The wall's colouring: the pressure along the duct against the outlet's, over the inlet's
    // dynamic pressure, and the speed, read from the cell next to each surface position.
    let dynamic = 0.5 * AIR_DENSITY * study.speed * study.speed;
    let last = samples.last().map_or(0.0, |r| r.outlet_pressure);
    let (mut pressure, mut speed) = (Vec::with_capacity(positions.len()), Vec::with_capacity(positions.len()));
    for (p, n) in positions.iter().zip(&normals) {
        // The air is inside the body: look in against the outward normal.
        let found = (1..=4).find_map(|k| {
            let at = std::array::from_fn(|a| p[a] - n[a] * dx * (0.5 + k as f64 * 0.75));
            grid.cell_at(at).filter(|&c| backend.is_fluid(c))
        });
        match found {
            Some(c) => {
                let rho = fields.density.get(c).copied().unwrap_or(1.0);
                let u = fields.velocity.get(c).copied().unwrap_or([0.0; 3]);
                pressure.push(Some(((setup.gauge_pressure(rho) - last) / dynamic) as f32));
                speed.push(Some(((u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt() * vs) as f32));
            }
            None => {
                pressure.push(None);
                speed.push(None);
            }
        }
    }
    let cell_count = grid.len();
    let kept = Kept {
        grid: CellGrid { origin: grid.origin, spacing: grid.spacing, cells: grid.cells },
        velocity: (0..cell_count).map(|c| fields.velocity.get(c).map_or([0.0; 3], |u| u.map(|x| (x * vs) as f32))).collect(),
        cp: (0..cell_count).map(|c| fields.density.get(c).map_or(0.0, |&rho| ((setup.gauge_pressure(rho) - last) / dynamic) as f32)).collect(),
        solid: (0..cell_count).map(|c| !backend.is_fluid(c)).collect(),
        axis,
        forward: e.forward,
        inside: true,
    };
    Ok(Solved {
        pressure_drop,
        mass_flow,
        inlet_mass_flow,
        inlet_pressure,
        outlet_pressure,
        max_velocity,
        reynolds: study.speed * cross / nu,
        fixed: grid_box,
        cells: cell_count as u64,
        steps: total,
        backend: backend.name(),
        warnings,
        seconds: started.elapsed().as_secs_f64(),
        kept,
        pressure,
        speed,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use craft_addin::craft_channel::design::Face;

    /// A round pipe along x from x = 0: radius `r` and length `len` (mm), `m` segments, faces F0
    /// the wall, F1 the inlet cap (x = 0) and F2 the outlet cap (x = len), per-face positions as
    /// SolidCraft's display mesh has them.
    pub(crate) fn pipe(r: f64, len: f64, m: usize) -> Body {
        let mut body =
            Body { name: "Pipe".into(), revision: 1, positions: vec![], normals: vec![], triangles: vec![], tri_face: vec![], faces: vec![] };
        let ring = |k: usize| {
            let phi = 2.0 * std::f64::consts::PI * (k % m) as f64 / m as f64;
            (r * phi.cos(), r * phi.sin())
        };
        let add = |body: &mut Body, pts: [[f64; 3]; 3], outward: [f64; 3], face: u32| {
            let [a, b, c] = pts;
            let (e1, e2) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
            let flip = n[0] * outward[0] + n[1] * outward[1] + n[2] * outward[2] < 0.0;
            let base = body.positions.len() as u32 / 3;
            let order: [usize; 3] = if flip { [0, 2, 1] } else { [0, 1, 2] };
            for i in order {
                body.positions.extend(pts[i]);
                body.normals.extend(outward.map(|v| v as f32));
            }
            body.triangles.extend([base, base + 1, base + 2]);
            body.tri_face.push(face);
        };
        for k in 0..m {
            let ((y0, z0), (y1, z1)) = (ring(k), ring(k + 1));
            let mid = [0.0, y0 + y1, z0 + z1];
            for pts in [[[0.0, y0, z0], [len, y0, z0], [len, y1, z1]], [[0.0, y0, z0], [len, y1, z1], [0.0, y1, z1]]] {
                add(&mut body, pts, mid, 0);
            }
            add(&mut body, [[0.0, 0.0, 0.0], [0.0, y0, z0], [0.0, y1, z1]], [-1.0, 0.0, 0.0], 1);
            add(&mut body, [[len, 0.0, 0.0], [len, y0, z0], [len, y1, z1]], [1.0, 0.0, 0.0], 2);
        }
        body.faces = vec![
            Face { name: "F0".into(), plane_normal: None },
            Face { name: "F1".into(), plane_normal: Some([-1.0, 0.0, 0.0]) },
            Face { name: "F2".into(), plane_normal: Some([1.0, 0.0, 0.0]) },
        ];
        body
    }

    pub(crate) fn study(cell: f64, speed: f64) -> Study {
        Study { inlet: vec!["F1".into()], outlet: vec!["F2".into()], speed, cell: Some(cell), backend: Choice::Cpu, ..Study::default() }
    }

    const NU: f64 = 1.81e-5 / AIR_DENSITY;

    /// Cells across the 10 mm pipe of the accuracy tests, its length (mm) and the inlet speed
    /// (m/s): Re = 0.03 x 0.01 / 1.503e-5 = 20.
    const CELLS: f64 = 12.0;
    const LENGTH: f64 = 60.0;
    const SPEED: f64 = 0.03;

    fn solve_pipe(d: f64, cells_per_10mm: f64) -> Solved {
        solve(&pipe(d / 2.0, LENGTH, 64), &study(0.010 / cells_per_10mm, SPEED), &|| false, &mut |_, _| {}).unwrap()
    }

    /// Hagen-Poiseuille's pressure drop of a pipe of diameter `d` (m) and length `l` (m).
    fn poiseuille(d: f64, l: f64) -> f64 {
        32.0 * NU * AIR_DENSITY * l * SPEED / (d * d)
    }

    /// The area-mean pressure (Pa) and the mass flow (kg/s) across the grid's plane `i` along x.
    fn plane(r: &Solved, i: usize) -> (f64, f64) {
        let (g, dyn_p) = (&r.kept.grid, 0.5 * AIR_DENSITY * SPEED * SPEED);
        let (mut p, mut q, mut n) = (0.0, 0.0, 0);
        for k in 0..g.cells[2] {
            for j in 0..g.cells[1] {
                let c = i + g.cells[0] * (j + g.cells[1] * k);
                if !r.kept.solid[c] {
                    p += f64::from(r.kept.cp[c]) * dyn_p;
                    q += AIR_DENSITY * f64::from(r.kept.velocity[c][0]) * g.spacing * g.spacing;
                    n += 1;
                }
            }
        }
        (p / f64::from(n), q)
    }

    /// A straight pipe at Re = 20 on 12 cells across, solved on the CPU scheme.
    ///
    /// Tolerances, from what the grid can do and measured (12 cells: reported drop 1.28 x Hagen-
    /// Poiseuille, mid-pipe gradient 1.10 x, inlet mass 0.98 x the exact one, outlet 1.06 x the
    /// inlet's; 16 cells: 1.32 x, outlet 1.07 x): (1) the fully developed gradient between a
    /// quarter and three quarters of the pipe is within 15 % of 32 mu U / D^2: the circle is
    /// 12 cells of staircase (its fluid area is about 2 % short, which alone makes the gradient 4 %
    /// high) and the uniform inlet is still developing at the first quarter; (2) the reported
    /// drop is the FieldCraft definition, the mean over each end's boundary layer of cells, and
    /// reads about 25 % more than the fully developed value: the inlet face's velocity-set cells
    /// sit above the pressure just inside them, and the developing entry costs about 6 %
    /// (K = 1.2 of a dynamic pressure) on top of Hagen-Poiseuille. It is within 0 to 45 % of
    /// 32 mu L U / D^2, a bias that stays the same between diameters, which is what a goal
    /// compares; (3) the outlet face's flow reads up to 10 % over the inlet's (boundary-node
    /// cells), but the flow across the middle plane is the exact rho U A within 4 % (it reads 2 % over: the staircase
    /// circle's cell count differs a little from plane to plane) and the inlet's within 5 %.
    #[test]
    fn a_pipe_follows_hagen_poiseuille_conserves_mass_repeats_and_streams() {
        let r = solve_pipe(10.0, CELLS);
        let hp = poiseuille(0.010, LENGTH * 1e-3);
        let ratio = r.pressure_drop / hp;
        assert!((1.0..1.45).contains(&ratio), "reported drop {} Pa is {ratio} x Hagen-Poiseuille's {hp}", r.pressure_drop);
        let g = &r.kept.grid;
        let n = g.cells[0];
        let (a, b) = (n / 4, 3 * n / 4);
        let slope = (plane(&r, a).0 - plane(&r, b).0) / ((b - a) as f64 * g.spacing);
        let expected = poiseuille(0.010, 1.0);
        assert!((slope / expected - 1.0).abs() < 0.15, "fully developed gradient {slope} Pa/m against {expected}");
        // Mass: the inlet carries the fluid area's worth (the staircase circle is about 2 % short),
        // the middle plane the same within 4 %, the outlet face within its boundary-node tolerance.
        let exact = AIR_DENSITY * SPEED * std::f64::consts::PI * 0.005 * 0.005;
        assert!((r.inlet_mass_flow / exact - 1.0).abs() < 0.04, "inlet {} against {exact}", r.inlet_mass_flow);
        let (_, mid) = plane(&r, n / 2);
        assert!((mid / exact - 1.0).abs() < 0.04, "middle plane {mid} against {exact}");
        assert!((mid / r.inlet_mass_flow - 1.0).abs() < 0.05, "middle plane {mid} against the inlet's {}", r.inlet_mass_flow);
        assert!((r.mass_flow / r.inlet_mass_flow - 1.0).abs() < 0.10, "outlet {} against the inlet's {}", r.mass_flow, r.inlet_mass_flow);
        assert!(r.pressure_drop > 0.0 && r.outlet_pressure.abs() < 0.2 * r.pressure_drop);
        // Streamlines are seeded at the inlet cap and run down the pipe.
        let set = r.kept.trace("Pipe", 1, &crate::streamlines::Settings::default()).unwrap();
        assert_eq!(set.check(), Ok(()));
        let first = set.lines.iter().map(|l| l.points[0]).fold(f64::MAX, f64::min);
        let last = set.lines.iter().map(|l| l.points[l.points.len() - 3]).fold(f64::MIN, f64::max);
        assert!(first < 2.0 && last > 40.0, "lines run from x = {first} to {last} mm");
        // The CPU scheme repeats to the last bit.
        let again = solve_pipe(10.0, CELLS);
        assert_eq!((again.pressure_drop, again.mass_flow, again.inlet_mass_flow), (r.pressure_drop, r.mass_flow, r.inlet_mass_flow));
    }

    #[test]
    fn a_wider_pipe_loses_less_pressure() {
        let (narrow, wide) = (solve_pipe(10.0, CELLS), solve_pipe(14.0, CELLS));
        assert!(wide.pressure_drop < narrow.pressure_drop, "{} Pa against {} Pa", wide.pressure_drop, narrow.pressure_drop);
        // Laminar: the drop goes as 1 / D^2 at a fixed speed (about 2 x here).
        let ratio = narrow.pressure_drop / wide.pressure_drop;
        assert!((1.5..2.6).contains(&ratio), "ratio {ratio}, ideal {}", (14.0f64 / 10.0).powi(2));
        assert!(wide.mass_flow > narrow.mass_flow, "the wider pipe passes more air at the same speed");
    }

    #[test]
    fn missing_or_wrong_end_faces_are_refused() {
        let body = pipe(5.0, LENGTH, 16);
        let code = |s: &Study, b: &Body| solve(b, s, &|| false, &mut |_, _| {}).err().map(|f| f.code().as_str().to_owned());
        let ok = study(0.001, SPEED);
        assert_eq!(code(&Study { inlet: vec![], ..ok.clone() }, &body).as_deref(), Some("fieldcraft.duct.no_inlet"));
        assert_eq!(code(&Study { outlet: vec![], ..ok.clone() }, &body).as_deref(), Some("fieldcraft.duct.no_outlet"));
        assert_eq!(code(&Study { inlet: vec!["gone".into()], ..ok.clone() }, &body).as_deref(), Some("fieldcraft.duct.face_missing"));
        assert_eq!(code(&Study { outlet: vec!["F1".into()], ..ok.clone() }, &body).as_deref(), Some("fieldcraft.duct.same_face"));
        // The wall is curved, not an end.
        assert_eq!(code(&Study { inlet: vec!["F0".into()], ..ok.clone() }, &body).as_deref(), Some("fieldcraft.duct.end_not_flat"));
        // The inlet and outlet at the same end, and a speed beyond the solver's range.
        assert_eq!(code(&Study { speed: 500.0, ..ok.clone() }, &body).as_deref(), Some("fieldcraft.duct.speed"));
        // A block's x = 0 face to its y = 0 face: not the two ends of one length.
        let block = crate::tests::block(100.0, 20.0, 10.0);
        let ends = |a: &str, b: &str| Study { inlet: vec![a.into()], outlet: vec![b.into()], ..ok.clone() };
        assert_eq!(code(&ends("F0", "F2"), &block).as_deref(), Some("fieldcraft.duct.not_opposite"));
        assert_eq!(code(&ends("F0", "F0"), &block).as_deref(), Some("fieldcraft.duct.same_face"));
        // Both on the x axis but the outlet at the same end as the inlet cannot happen on a block;
        // two ends of the y axis are fine for the checks (the solve then needs a gpu-free grid).
    }
}
