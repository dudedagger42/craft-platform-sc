//! The quick stress check: one body, fixed faces, a force or a pressure on other faces, solved
//! by FieldCraft's grid step (`fieldcraft_fcm_step`) and read back at the host's mesh positions.

use craft_addin::craft_channel::design::Body;
use craft_addin::craft_channel::message::Failure;
use craft_addin::refuse;
use fieldcraft_fcm::Options;
use fieldcraft_fcm_step::{Face, Part, Problem};
use fieldcraft_model::{
    BoundaryCondition, Distribution, Elastic, GeometryRef, Load, Material, Model, Procedure, Section, SectionKind, Set, Step, Target,
};

use crate::field;

/// Built-in materials: typical handbook values, labelled as such. A real check enters the grade's.
pub struct Mat {
    pub id: &'static str,
    pub label: &'static str,
    pub young: f64,
    pub poisson: f64,
    pub density: f64,
}

pub const MATERIALS: [Mat; 3] = [
    Mat { id: "steel", label: "Steel", young: 200e9, poisson: 0.30, density: 7850.0 },
    Mat { id: "al6061", label: "Al 6061-T6", young: 68.9e9, poisson: 0.33, density: 2700.0 },
    Mat { id: "abs", label: "ABS", young: 2.1e9, poisson: 0.35, density: 1050.0 },
];

/// Cells along the body's bounding-box diagonal.
pub const FINENESS: [(&str, &str, f64); 3] = [("coarse", "Coarse (fast)", 12.0), ("medium", "Medium", 20.0), ("fine", "Fine (slower)", 28.0)];

#[derive(Clone, Copy, PartialEq)]
pub enum LoadKind {
    Force,
    Pressure,
}

pub struct Study {
    /// Supports and loads as persistent face names (`f<i>` for a face without a usable name),
    /// resolved against each body that is solved, so a rebuild that renumbers faces keeps them.
    pub fixed: Vec<String>,
    pub loaded: Vec<String>,
    pub load: LoadKind,
    /// Newtons, total over the loaded faces.
    pub force: [f64; 3],
    /// MPa, positive pushes into the faces.
    pub pressure: f64,
    pub material: usize,
    pub fineness: usize,
}

impl Default for Study {
    fn default() -> Self {
        Study { fixed: Vec::new(), loaded: Vec::new(), load: LoadKind::Force, force: [0.0, 0.0, -1000.0], pressure: 1.0, material: 0, fineness: 1 }
    }
}

/// The names that stand for faces `indices` of `body`: what a study stores (an old study that
/// stored indices is converted with this on load).
pub fn names_of(body: &Body, indices: &[u32]) -> Vec<String> {
    indices.iter().map(|&i| face_name(body, i)).collect()
}

/// The faces of `body` that `names` mean, or the refusal `fieldcraft.stress.face_missing`
/// naming the first that is not there.
pub fn resolve(body: &Body, names: &[String]) -> Result<Vec<u32>, Failure> {
    names
        .iter()
        .map(|n| {
            (0..body.faces.len() as u32).find(|&i| face_name(body, i) == *n).ok_or_else(|| {
                refuse(
                    "fieldcraft.stress.face_missing",
                    &format!("Face {n} is not on {} any more: pick the supports and loads again.", body.name),
                    "faces",
                )
            })
        })
        .collect()
}

pub struct Solved {
    /// Per host position: von Mises stress (MPa) and displacement (mm).
    pub von_mises: Vec<Option<f32>>,
    pub displacement: Vec<Option<f32>>,
    /// The same displacement as x, y, z components (mm), for the Vectors arrows.
    pub displacement_vector: Vec<Option<[f32; 3]>>,
    pub peak_stress: Option<(f64, String)>,
    pub peak_displacement: Option<f64>,
    pub applied: [f64; 3],
    pub reaction: [f64; 3],
    pub unknowns: String,
    /// kg, from the material's density and the solved volume.
    pub mass: f64,
    pub warnings: Vec<String>,
    pub seconds: f64,
}

/// The name a face takes in the model: its persistent name where a set can hold it.
pub fn face_name(body: &Body, i: u32) -> String {
    let persistent = body.faces.get(i as usize).map(|f| f.name.as_str()).unwrap_or_default();
    if !persistent.is_empty() && GeometryRef::face(body.name.as_str(), persistent).is_ok() { persistent.to_owned() } else { format!("f{i}") }
}

fn refs(body: &Body, faces: &[u32]) -> Result<Vec<GeometryRef>, Failure> {
    faces
        .iter()
        .map(|&f| GeometryRef::face(body.name.as_str(), face_name(body, f).as_str()))
        .collect::<Result<_, _>>()
        .map_err(|e| refuse("fieldcraft.stress.face_name", &format!("A face of {} cannot be named in a FieldCraft model: {e}", body.name), "faces"))
}

fn model_error(e: impl std::fmt::Display) -> Failure {
    refuse("fieldcraft.stress.model", &format!("The study cannot be set up: {e}"), "")
}

/// The FieldCraft model of the study: the same one the hand-off writes.
pub fn model(body: &Body, study: &Study) -> Result<Model, Failure> {
    if study.fixed.is_empty() {
        return Err(refuse("fieldcraft.stress.no_support", "Nothing holds the part: select the fixed faces and press Use selection.", "fixed faces"));
    }
    if study.loaded.is_empty() {
        return Err(refuse("fieldcraft.stress.no_load", "Nothing loads the part: select the loaded faces and press Use selection.", "loaded faces"));
    }
    let (fixed, loaded) = (resolve(body, &study.fixed)?, resolve(body, &study.loaded)?);
    if fixed.iter().any(|f| loaded.contains(f)) {
        return Err(refuse("fieldcraft.stress.overlap", "A face is both fixed and loaded: pick them again.", "faces"));
    }
    let mat = MATERIALS.get(study.material).ok_or_else(|| refuse("fieldcraft.stress.material", "Choose a material.", "material"))?;
    let load = match study.load {
        LoadKind::Force => {
            let size = study.force.iter().map(|c| c * c).sum::<f64>().sqrt();
            if !(size > 0.0) || !size.is_finite() || size > 1e9 {
                return Err(refuse("fieldcraft.stress.force", "The force is zero or out of range (up to 1e9 N).", "force"));
            }
            Load::Force { target: Target::Set("loaded".into()), vector: study.force, distribution: Distribution::Total }
        }
        LoadKind::Pressure => {
            if !study.pressure.is_finite() || study.pressure == 0.0 || study.pressure.abs() > 1e4 {
                return Err(refuse("fieldcraft.stress.pressure", "The pressure is zero or out of range (up to 10,000 MPa).", "pressure"));
            }
            Load::Pressure { set: "loaded".into(), magnitude: study.pressure * 1e6 }
        }
    };
    let all = GeometryRef::body(body.name.as_str()).map_err(model_error)?;
    let mut m = Model::default();
    m.add_set("all", Set::of_geometry(vec![all])).map_err(model_error)?;
    m.add_set("fixed", Set::of_geometry(refs(body, &fixed)?)).map_err(model_error)?;
    m.add_set("loaded", Set::of_geometry(refs(body, &loaded)?)).map_err(model_error)?;
    let material =
        Material { elastic: Some(Elastic::Isotropic { young: mat.young, poisson: mat.poisson }), density: Some(mat.density), ..Default::default() };
    m.add_material(mat.id, material).map_err(model_error)?;
    let section =
        Section { set: "all".into(), material: mat.id.into(), kind: SectionKind::Solid {}, formulation: Default::default(), reference_point: None };
    m.add_section("Solid", section).map_err(model_error)?;
    m.add_boundary_condition("Fixed", BoundaryCondition::Fixed { target: Target::Set("fixed".into()) }).map_err(model_error)?;
    m.add_load("Load", load).map_err(model_error)?;
    let mut step = Step::new("Load", Procedure::Static {});
    step.boundary_conditions.insert("Fixed".into());
    step.loads.insert("Load".into());
    m.add_step(step, None).map_err(model_error)?;
    Ok(m)
}

fn solver_error(e: fieldcraft_fcm_step::Error) -> Failure {
    let text = e.to_string();
    refuse("fieldcraft.stress.solver", &format!("FieldCraft could not solve this: {text}"), "")
}

/// Whether the solver stopped because it was asked to.
fn cancelled_error(e: &fieldcraft_fcm_step::Error) -> bool {
    match e {
        fieldcraft_fcm_step::Error::Model(fieldcraft_model::Error::Cancelled) => true,
        fieldcraft_fcm_step::Error::Grid(g) => g.is_cancelled(),
        _ => false,
    }
}

/// Solves the study on `body`. `cancelled` is looked at between the stages (mesh, assemble, solve,
/// recover) and, through the solver's own cooperative stop, inside them; a stop returns
/// `craft_addin::stopped()` and keeps nothing.
pub fn solve(body: &Body, study: &Study, cancelled: &(dyn Fn() -> bool + Sync), progress: &mut dyn FnMut(f64, &str)) -> Result<Solved, Failure> {
    let stop = fieldcraft_model::progress::Progress::new();
    let finished = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                if cancelled() {
                    stop.cancel();
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        let r = fieldcraft_model::progress::scoped(Some(stop.clone()), || solve_stages(body, study, cancelled, progress));
        finished.store(true, std::sync::atomic::Ordering::Relaxed);
        r
    })
}

fn solve_stages(body: &Body, study: &Study, cancelled: &(dyn Fn() -> bool + Sync), progress: &mut dyn FnMut(f64, &str)) -> Result<Solved, Failure> {
    let check = || if cancelled() { Err(craft_addin::stopped()) } else { Ok(()) };
    let solver_error = |e: fieldcraft_fcm_step::Error| if cancelled_error(&e) { craft_addin::stopped() } else { solver_error(e) };
    let started = std::time::Instant::now();
    let model = model(body, study)?;
    let positions = field::positions_si(body);
    let tris = field::triangles(body);
    check()?;
    check()?;
    progress(0.05, "Building the surface");
    let surface = fieldcraft_fcm_step::surface(body.name.as_str(), &positions, &tris, &body.tri_face, field::weld_si()).map_err(solver_error)?;
    let faces = (0..body.faces.len() as u32)
        .map(|i| Face { name: face_name(body, i), plane_normal: body.faces.get(i as usize).and_then(|f| f.plane_normal) })
        .collect();
    let part = Part::new(body.name.as_str(), surface, faces);
    check()?;
    let step = fieldcraft_fcm_step::step(&model, None).map_err(solver_error)?;
    let mut warnings = Vec::new();
    let (material, material_name) = fieldcraft_fcm_step::material(&model, body.name.as_str(), &mut warnings).map_err(solver_error)?;
    let per_diagonal = FINENESS.get(study.fineness).map_or(20.0, |f| f.2);
    let options = Options { degree: 3, refine: 1, ..Options::new(field::diagonal(&positions) / per_diagonal) };
    let limits = fieldcraft_solver::Limits::default();
    let problem = Problem { model: &model, step, part: &part, material: &material, material_name, options: &options, limits: &limits, at: &[] };
    check()?;
    progress(0.15, "Solving (finite cell method)");
    let solved = fieldcraft_fcm_step::solve(&problem, warnings).map_err(solver_error)?;
    check()?;
    progress(0.9, "Reading the result back");
    let nearest = field::nearest(&solved.sampled.points, &positions);
    let reads: Vec<_> = nearest.iter().map(|n| n.and_then(|i| solved.sampled.values.get(i).copied().flatten())).collect();
    let von_mises = reads.iter().map(|r| r.map(|(_, s)| (fieldcraft_fem::von_mises(&s) / 1e6) as f32)).collect();
    let displacement = reads.iter().map(|r| r.map(|(u, _)| (fieldcraft_fem::frame::norm(u) * 1e3) as f32)).collect();
    let displacement_vector = reads.iter().map(|r| r.map(|(u, _)| [(u[0] * 1e3) as f32, (u[1] * 1e3) as f32, (u[2] * 1e3) as f32])).collect();
    let stats = &solved.solution.stats;
    Ok(Solved {
        von_mises,
        displacement,
        displacement_vector,
        peak_stress: solved.max_von_mises.map(|p| (p.value / 1e6, part.face_name(p.face))),
        peak_displacement: solved.max_displacement.map(|p| p.value * 1e3),
        applied: solved.applied_total,
        reaction: solved.reaction_total,
        unknowns: format!("{} unknowns", stats.unknowns),
        mass: stats.volume * MATERIALS.get(study.material).map_or(0.0, |m| m.density),
        warnings: solved.warnings,
        seconds: started.elapsed().as_secs_f64(),
    })
}
