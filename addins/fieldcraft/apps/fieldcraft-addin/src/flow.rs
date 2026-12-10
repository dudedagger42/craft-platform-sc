//! The quick airflow check: one body in a free stream of air, solved by FieldCraft's lattice
//! Boltzmann solver on the GPU (`fieldcraft_lbm_gpu`), the pressure and the speed next to the
//! body read back at the host's mesh positions.
//!
//! A look, not a certified result: the stream starts at rest and runs for about one and a
//! half passes of the box, with a large-eddy model (Vreman) and the regularised collision.

use craft_addin::craft_channel::design::Body;
use craft_addin::craft_channel::message::Failure;
use craft_addin::refuse;
use fieldcraft_lbm::backend::{Backend, Choice, Fields};
use fieldcraft_lbm::{Flow, Limits, Obstacle, Setup};
use fieldcraft_model::{
    BoxFaces, Collision, FaceCondition, Fluid, FluidDomain, HrrSigma, Material, Model, Outflow, Procedure, Profile, Step, Turbulence, WallTreatment,
};

use crate::field;
use crate::streamlines::Kept;
use fieldcraft_render::flow::CellGrid;

pub const DIRECTIONS: [(&str, &str); 6] = [("+x", "+X"), ("-x", "−X"), ("+y", "+Y"), ("-y", "−Y"), ("+z", "+Z"), ("-z", "−Z")];
/// Cells across the body's largest size.
pub const RESOLUTION: [(&str, &str, f64); 3] = [("24", "Quick (24 cells across)", 24.0), ("32", "Normal (32)", 32.0), ("48", "Fine (48)", 48.0)];
/// Air at 20 °C.
const AIR_DENSITY: f64 = 1.204;
const AIR_VISCOSITY: f64 = 1.81e-5;
/// The stream's lattice speed: Mach about 0.09 on the lattice, as FieldCraft's bluff-body runs.
const LATTICE_SPEED: f64 = 0.05;
const MAX_LATTICE_SPEED: f64 = 0.11;
/// The smallest lattice viscosity: τ = 0.5 + 3ν stays above the solver's 0.5001 floor.
const MIN_LATTICE_NU: f64 = 4e-5;
/// The box around the body, in body sizes: upstream, downstream, each side.
const UPSTREAM: f64 = 1.5;
const DOWNSTREAM: f64 = 4.0;
const SIDE: f64 = 1.5;
/// Box lengths the stream travels in the run.
const PASSES: f64 = 1.5;
const MAX_CELLS: u64 = 8_000_000;

#[derive(Clone)]
pub struct Study {
    pub direction: usize,
    /// m/s
    pub speed: f64,
    pub resolution: usize,
    /// A goals run fixes the grid at its first point: the spacing and the box, reused by every
    /// later point so the goal is not a step function of the geometry's voxelisation.
    pub fixed: Option<Fixed>,
    /// A goals run's cell spacing (m), from its plan, for the first point's grid.
    pub cell: Option<f64>,
    pub backend: Choice,
}

impl Default for Study {
    fn default() -> Self {
        Study { direction: 0, speed: 10.0, resolution: 1, fixed: None, cell: None, backend: Choice::Device }
    }
}

/// The grid of a solve in SI: cell spacing and the box, whole cells along each axis.
#[derive(Clone, Debug, PartialEq)]
pub struct Fixed {
    pub dx: f64,
    pub min: [f64; 3],
    pub max: [f64; 3],
}

/// The box and spacing for a body of extent `lo`..`hi` and largest size `size`.
fn frame(lo: [f64; 3], hi: [f64; 3], size: f64, axis: usize, sign: f64, resolution: usize, cell: Option<f64>) -> (Fixed, Vec<String>) {
    let mut dx = cell.filter(|c| *c > 0.0).unwrap_or(size / RESOLUTION.get(resolution).map_or(32.0, |r| r.2));
    let mut min = [0.0; 3];
    let mut max = [0.0; 3];
    for a in 0..3 {
        if a == axis {
            let (up, down) = (UPSTREAM * size, DOWNSTREAM * size);
            if sign > 0.0 {
                min[a] = lo[a] - up;
                max[a] = hi[a] + down;
            } else {
                min[a] = lo[a] - down;
                max[a] = hi[a] + up;
            }
        } else {
            min[a] = lo[a] - SIDE * size;
            max[a] = hi[a] + SIDE * size;
        }
    }
    let cells = |dx: f64| (0..3).map(|a| ((max[a] - min[a]) / dx).ceil() as u64).product::<u64>();
    let mut warnings = Vec::new();
    while cells(dx) > MAX_CELLS {
        dx *= 1.1;
    }
    // The box is a whole number of cells along each axis.
    for a in 0..3 {
        max[a] = min[a] + ((max[a] - min[a]) / dx).ceil() * dx;
    }
    if (size / dx) < RESOLUTION.get(resolution).map_or(32.0, |r| r.2) - 0.5 {
        warnings.push(format!(
            "the grid was coarsened to {:.0} cells across the body to stay within {} million cells",
            size / dx,
            MAX_CELLS / 1_000_000
        ));
    }
    (Fixed { dx, min, max }, warnings)
}

/// The lattice the stream runs on: it keeps its relaxation time above 0.5001, so at high
/// Reynolds numbers the stream goes faster on the lattice (to a Mach number near 0.2), and past
/// that the air is taken more viscous, which lowers the Reynolds number the check runs at.
pub struct Lattice {
    pub dt: f64,
    pub nu: f64,
    pub nu_air: f64,
    pub reynolds: f64,
    /// The air had to be taken more viscous: drag is not indicative.
    pub clamped: bool,
}

pub fn lattice(speed: f64, size: f64, dx: f64) -> Lattice {
    let nu_air = AIR_VISCOSITY / AIR_DENSITY;
    let reynolds = speed * size / nu_air;
    let lattice_speed = (MIN_LATTICE_NU * reynolds / (size / dx)).clamp(LATTICE_SPEED, MAX_LATTICE_SPEED);
    let dt = lattice_speed * dx / speed;
    let nu = nu_air.max(MIN_LATTICE_NU * dx * dx / dt);
    Lattice { dt, nu, nu_air, reynolds, clamped: nu > nu_air * 1.01 }
}

/// What a plan needs of the run's grid before any solve: the spacing (mm) the first point would
/// use and whether drag would be indicative there.
pub struct Preview {
    pub cell_mm: f64,
    pub clamped: bool,
}

pub fn preview(body: &Body, study: &Study) -> Result<Preview, Failure> {
    if !(study.speed > 0.0 && study.speed <= 100.0) {
        return Err(refuse("fieldcraft.flow.speed", "The air speed is 0 to 100 m/s here: beyond that air is not nearly incompressible.", "speed"));
    }
    let positions = field::positions_si(body);
    let (lo, hi) = field::bounds(&positions);
    let size = (0..3).map(|a| hi[a] - lo[a]).fold(0.0_f64, f64::max);
    if !(size > 0.0) {
        return Err(refuse("fieldcraft.flow.empty", "The body has no size.", "body"));
    }
    let (fixed, _) = match &study.fixed {
        Some(f) => (f.clone(), Vec::new()),
        None => frame(lo, hi, size, study.direction / 2, if study.direction.is_multiple_of(2) { 1.0 } else { -1.0 }, study.resolution, study.cell),
    };
    Ok(Preview { cell_mm: fieldcraft_model::units::to_geometry_length(fixed.dx), clamped: lattice(study.speed, size, fixed.dx).clamped })
}

pub struct Solved {
    /// Per host position: the pressure coefficient against the free stream, and the speed one to
    /// two cells off the wall (m/s).
    pub pressure: Vec<Option<f32>>,
    pub speed: Vec<Option<f32>>,
    /// The pressure force on the body along the stream (N).
    pub drag: f64,
    /// Dynamic pressure times the body's frontal (bounding box) area, in N: what a drag is
    /// compared against to tell a reading from noise.
    pub drag_scale: f64,
    /// The fastest air anywhere in the box (m/s), averaged over the last fifth of the run.
    pub max_velocity: f64,
    /// The air was taken more viscous to stay on the lattice: drag is not indicative.
    pub clamped: bool,
    /// The grid this solve used, for the next point of a goals run.
    pub fixed: Fixed,
    pub cells: u64,
    pub steps: u64,
    pub backend: String,
    pub reynolds: f64,
    pub warnings: Vec<String>,
    pub seconds: f64,
    /// The velocity and pressure over the whole grid, for streamlines.
    pub kept: Kept,
}

fn lbm_error(e: fieldcraft_lbm::Error) -> Failure {
    refuse("fieldcraft.flow.solver", &format!("FieldCraft could not run the flow: {e}"), "")
}

fn setup_error(e: impl std::fmt::Display) -> Failure {
    refuse("fieldcraft.flow.model", &format!("The flow cannot be set up: {e}"), "")
}

/// Drag readings smaller than this share of dynamic pressure times frontal area are below what
/// the grid's surface pressure can resolve.
const DRAG_NOISE: f64 = 0.15;

impl Solved {
    /// The drag as text: a number, or an honest "about zero" when it is within the noise.
    pub fn drag_text(&self) -> String {
        if self.drag.abs() < DRAG_NOISE * self.drag_scale {
            "≈ 0 N (below resolution)".into()
        } else {
            format!("{:.3} N", self.drag)
        }
    }
}

pub fn solve(body: &Body, study: &Study, cancelled: &dyn Fn() -> bool, on_progress: &mut dyn FnMut(f64, &str)) -> Result<Solved, Failure> {
    let started = std::time::Instant::now();
    if !(study.speed > 0.0 && study.speed <= 100.0) {
        return Err(refuse("fieldcraft.flow.speed", "The air speed is 0 to 100 m/s here: beyond that air is not nearly incompressible.", "speed"));
    }
    let positions = field::positions_si(body);
    let normals = field::normals(body);
    let tris = field::triangles(body);
    let (lo, hi) = field::bounds(&positions);
    let size = (0..3).map(|a| hi[a] - lo[a]).fold(0.0_f64, f64::max);
    if !(size > 0.0) {
        return Err(refuse("fieldcraft.flow.empty", "The body has no size.", "body"));
    }
    let (axis, sign) = (study.direction / 2, if study.direction.is_multiple_of(2) { 1.0 } else { -1.0 });
    let (grid_box, mut warnings) = match &study.fixed {
        Some(f) => {
            // Every cell of margin the stream needs around the body, as the first point had.
            let margin = 1.5 * f.dx;
            if (0..3).any(|a| lo[a] < f.min[a] + margin || hi[a] > f.max[a] - margin) {
                return Err(refuse(
                    "fieldcraft.flow.outgrew",
                    "The body no longer fits the grid fixed at the start of the run: it grew past the box.",
                    "parameter",
                ));
            }
            (f.clone(), Vec::new())
        }
        None => frame(lo, hi, size, axis, sign, study.resolution, study.cell),
    };
    let (dx, min, max) = (grid_box.dx, grid_box.min, grid_box.max);

    let mut faces = BoxFaces::default();
    let inlet =
        FaceCondition::Velocity { velocity: std::array::from_fn(|a| if a == axis { sign * study.speed } else { 0.0 }), profile: Profile::Uniform };
    let outlet = FaceCondition::Pressure { pressure: 0.0, outflow: Outflow::Convective, sigma: None };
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
            *fmin = FaceCondition::Slip {};
            *fmax = FaceCondition::Slip {};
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
    let length = max[axis] - min[axis];
    let end_time = PASSES * length / study.speed;
    // The lattice keeps its relaxation time above 0.5001: at high Reynolds numbers the stream
    // goes faster on the lattice (to a Mach number near 0.2), and past that the air is taken
    // more viscous, which lowers the Reynolds number the check runs at (said in a warning).
    let lat = lattice(study.speed, size, dx);
    let (dt, nu, nu_air, reynolds) = (lat.dt, lat.nu, lat.nu_air, lat.reynolds);
    if lat.clamped {
        warnings.push(format!(
            "the grid cannot resolve air at this Reynolds number ({reynolds:.0}): the check runs at {:.0} (the air taken {:.1} times as viscous); the pressure pattern is indicative, drag is not",
            study.speed * size / nu,
            nu / nu_air
        ));
    }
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
    let surface = fieldcraft_fcm_step::surface(body.name.as_str(), &positions, &tris, &body.tri_face, field::weld_si())
        .map_err(|e| refuse("fieldcraft.flow.surface", &format!("The body's surface is not closed: {e}"), "body"))?;
    let names = (0..body.faces.len() as u32).map(|i| crate::stress::face_name(body, i)).collect();
    let obstacles = [Obstacle { body: body.name.clone(), surface, faces: names, exact: Vec::new() }];
    let limits = Limits { max_cells: MAX_CELLS * 2, max_steps: 2_000_000, max_cell_updates: 2_000_000_000_000, ..Limits::default() };
    let setup = Setup::new(&model, None, &obstacles, &limits).map_err(lbm_error)?;
    warnings.extend(setup.warnings.iter().cloned());
    let flow = Flow::new(&setup, &obstacles).map_err(lbm_error)?;
    let mut backend = match fieldcraft_lbm::backend::backend(study.backend, flow, &setup) {
        Ok(b) => b,
        Err(e) if study.backend == Choice::Device => {
            return Err(refuse("fieldcraft.flow.no_gpu", &format!("The quick airflow check needs a GPU and none could be used: {e}"), ""));
        }
        Err(e) => return Err(lbm_error(e)),
    };
    let total = setup.steps;
    let surface_reader = Surface { positions: &positions, normals: &normals, tris: &tris, dx, min, max, axis, sign, speed: study.speed };
    // The goal is the mean over the last fifth of the run: a bluff body sheds, so one end-of-run
    // reading would be a random point of the cycle.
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
        on_progress(0.05 + 0.80 * done as f64 / total as f64, &format!("Flow step {done} of {total}"));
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
        samples.push(surface_reader.read(&setup, &*backend, &fields));
        last_fields = Some(fields);
    }
    on_progress(0.93, "Reading the flow at the surface");
    let (Some(fields), Some(reading)) = (last_fields, samples.last()) else {
        return Err(refuse("fieldcraft.flow.solver", "The flow produced no reading.", ""));
    };
    let mean = |f: fn(&Reading) -> f64| samples.iter().map(f).sum::<f64>() / samples.len() as f64;
    let (drag, max_velocity) = (mean(|r| r.drag), mean(|r| r.max_velocity));
    let (pressure, speed, reference) = (reading.pressure.clone(), reading.speed.clone(), reading.reference);
    let (vs, grid) = (setup.velocity_scale(), &setup.grid);
    let dynamic = 0.5 * AIR_DENSITY * study.speed * study.speed;
    // The whole field stays: streamlines are traced from it, and re-traced when the user changes
    // their count or colour, without solving again.
    let cell_count = grid.len();
    let kept = Kept {
        grid: CellGrid { origin: grid.origin, spacing: grid.spacing, cells: grid.cells },
        velocity: (0..cell_count).map(|c| fields.velocity.get(c).map_or([0.0; 3], |u| u.map(|x| (x * vs) as f32))).collect(),
        cp: (0..cell_count).map(|c| fields.density.get(c).map_or(0.0, |&rho| ((setup.gauge_pressure(rho) - reference) / dynamic) as f32)).collect(),
        solid: (0..cell_count).map(|c| !backend.is_fluid(c)).collect(),
        axis,
        forward: sign > 0.0,
        inside: false,
    };
    if pressure.iter().any(Option::is_none) {
        warnings.push("some surface points found no fluid cell within four cells of the wall and have no value".into());
    }
    Ok(Solved {
        pressure,
        speed,
        drag,
        drag_scale: {
            let (lo, hi) = field::bounds(&positions);
            dynamic * (0..3).filter(|&a| a != axis).map(|a| hi[a] - lo[a]).product::<f64>()
        },
        max_velocity,
        clamped: lat.clamped,
        fixed: grid_box,
        cells: grid.len() as u64,
        steps: total,
        backend: backend.name(),
        reynolds: study.speed * size / nu,
        warnings,
        seconds: started.elapsed().as_secs_f64(),
        kept,
    })
}

/// Reads of the last fifth of the run.
const TAIL_SAMPLES: usize = 5;

/// The body and the box a reading is taken against.
struct Surface<'a> {
    positions: &'a [[f64; 3]],
    normals: &'a [[f64; 3]],
    tris: &'a [[u32; 3]],
    dx: f64,
    min: [f64; 3],
    max: [f64; 3],
    axis: usize,
    sign: f64,
    speed: f64,
}

/// One look at the flow: the surface pressure coefficient and speed per host position, the
/// pressure force along the stream (N), the fastest air in the box (m/s) and the reference pressure.
struct Reading {
    pressure: Vec<Option<f32>>,
    speed: Vec<Option<f32>>,
    drag: f64,
    max_velocity: f64,
    reference: f64,
}

impl Surface<'_> {
    fn read(&self, setup: &Setup, backend: &dyn Backend, fields: &Fields) -> Reading {
        let (dx, axis, sign) = (self.dx, self.axis, self.sign);
        let vs = setup.velocity_scale();
        let grid = &setup.grid;
        // The free stream's pressure, two cells in from the inlet on the box's centre line: the
        // surface pressure is read against it, as a pressure coefficient.
        let reference = {
            let mut at: [f64; 3] = std::array::from_fn(|a| 0.5 * (self.min[a] + self.max[a]));
            at[axis] = if sign > 0.0 { self.min[axis] + 2.5 * dx } else { self.max[axis] - 2.5 * dx };
            grid.cell_at(at)
                .filter(|&c| backend.is_fluid(c))
                .and_then(|c| fields.density.get(c).copied())
                .map(|rho| setup.gauge_pressure(rho))
                .unwrap_or(0.0)
        };
        let dynamic = 0.5 * AIR_DENSITY * self.speed * self.speed;
        let mut pressure = Vec::with_capacity(self.positions.len());
        let mut speed = Vec::with_capacity(self.positions.len());
        for (p, n) in self.positions.iter().zip(self.normals) {
            let mut found = None;
            for k in 1..=4 {
                let at = std::array::from_fn(|a| p[a] + n[a] * dx * (0.5 + k as f64 * 0.75));
                if let Some(c) = grid.cell_at(at)
                    && backend.is_fluid(c)
                {
                    found = Some(c);
                    break;
                }
            }
            match found {
                Some(c) => {
                    let rho = fields.density.get(c).copied().unwrap_or(1.0);
                    let u = fields.velocity.get(c).copied().unwrap_or([0.0; 3]);
                    pressure.push(Some(((setup.gauge_pressure(rho) - reference) / dynamic) as f32));
                    speed.push(Some(((u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt() * vs) as f32));
                }
                None => {
                    pressure.push(None);
                    speed.push(None);
                }
            }
        }
        // The pressure force: -p n dA over the triangles, the mean of the corners' pressures.
        let mut force = [0.0; 3];
        for t in self.tris {
            let [a, b, c] = t.map(|i| i as usize);
            let (Some(pa), Some(pb), Some(pc)) = (self.positions.get(a), self.positions.get(b), self.positions.get(c)) else { continue };
            let corners: Vec<f64> = [a, b, c].iter().filter_map(|&i| pressure.get(i).copied().flatten()).map(f64::from).collect();
            if corners.is_empty() {
                continue;
            }
            let mean = dynamic * corners.iter().sum::<f64>() / corners.len() as f64;
            let (e1, e2) = ([pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]], [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]]);
            let area_vector = [(e1[1] * e2[2] - e1[2] * e2[1]) / 2.0, (e1[2] * e2[0] - e1[0] * e2[2]) / 2.0, (e1[0] * e2[1] - e1[1] * e2[0]) / 2.0];
            for k in 0..3 {
                force[k] -= mean * area_vector[k];
            }
        }
        let max_velocity = (0..grid.len())
            .filter(|&c| backend.is_fluid(c))
            .filter_map(|c| fields.velocity.get(c))
            .map(|u| (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt() * vs)
            .fold(0.0_f64, f64::max);
        Reading { pressure, speed, drag: force[axis] * sign, max_velocity, reference }
    }
}
