//! Streamlines through a solved airflow, drawn by the host as `overlay@0` polylines.
//!
//! The solve keeps the lattice's velocity and pressure ([`Kept`]) so the user can change the
//! count and the colouring without solving again. Tracing is `fieldcraft_render::flow` (no GPU):
//! the grid is the solver's, velocities are SI (m/s, scaled by `setup.velocity_scale()` when
//! kept), and the overlay is in the host's millimetres.

use craft_addin::craft_channel::overlay::{FieldInfo, Legend, PointField, Polyline, Set};
use fieldcraft_model::units::to_geometry_length;
use fieldcraft_render::Vec3;
use fieldcraft_render::flow::{CellGrid, face_seeds, sample_with, streamlines};

/// Most streamlines the Results row offers (the schema allows 2000).
pub const MAX_COUNT: usize = 500;
pub const DEFAULT_COUNT: usize = 64;
/// Most points sent in one set: the add-in's own cap, far under the schema's 2 million, since the
/// host draws a coloured run as one line and caps those at 20 thousand.
pub const MAX_POINTS: usize = 200_000;
/// One point in this many of the half-cell trace is kept (always the last).
const STRIDE: usize = 2;

pub const SET_ID: &str = "streamlines";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Colour {
    Speed,
    Pressure,
}

impl Colour {
    pub const ALL: [(&'static str, &'static str); 2] = [("speed", "Speed"), ("pressure", "Pressure (Cp)")];

    pub fn key(self) -> &'static str {
        match self {
            Colour::Speed => "speed",
            Colour::Pressure => "pressure",
        }
    }

    pub fn of(key: &str) -> Option<Colour> {
        match key {
            "speed" => Some(Colour::Speed),
            "pressure" => Some(Colour::Pressure),
            _ => None,
        }
    }
}

/// Where the streamlines start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Seed {
    Inlet,
    Face,
    Point,
}

impl Seed {
    pub const ALL: [(&'static str, &'static str); 3] = [("inlet", "Inlet"), ("face", "Picked face"), ("point", "Picked point")];

    pub fn key(self) -> &'static str {
        match self {
            Seed::Inlet => "inlet",
            Seed::Face => "face",
            Seed::Point => "point",
        }
    }

    pub fn of(key: &str) -> Option<Seed> {
        Seed::ALL.iter().find(|(k, _)| *k == key).map(|(k, _)| match *k {
            "face" => Seed::Face,
            "point" => Seed::Point,
            _ => Seed::Inlet,
        })
    }
}

/// What the Results rows set.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    pub show: bool,
    pub count: usize,
    pub colour: Colour,
    pub seed: Seed,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { show: true, count: DEFAULT_COUNT, colour: Colour::Speed, seed: Seed::Inlet }
    }
}

/// How far off the surface a seed starts, in cells (the note: 1.5 cells).
pub const SEED_OFFSET_CELLS: f64 = 1.5;
/// Half the width of a patch around a picked point, in cells.
const POINT_RADIUS_CELLS: f64 = 3.0;

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let n = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    (n > 1e-300).then(|| [a[0] / n, a[1] / n, a[2] / n])
}

/// Seeds `count` metres-unit points on `face` of `body` (area-weighted over its triangles, a
/// regular spread), each moved 1.5 cells along the face normal times `sign` (+1 outside a
/// free-stream body, -1 for a duct's inlet cap, inside the air).
pub fn face_patch(body: &craft_addin::craft_channel::design::Body, face: u32, count: usize, cell: f64, sign: f64) -> Vec<Vec3> {
    let pos = crate::field::positions_si(body);
    let tris = crate::field::triangles(body);
    let mut corners = Vec::new();
    for (t, f) in tris.iter().zip(&body.tri_face) {
        if *f != face {
            continue;
        }
        let p = t.map(|i| pos.get(i as usize).copied());
        if let [Some(a), Some(b), Some(c)] = p {
            let n = cross(sub(b, a), sub(c, a));
            let area = 0.5 * (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if let Some(n) = unit(n) {
                corners.push((a, b, c, n, area));
            }
        }
    }
    let total: f64 = corners.iter().map(|c| c.4).sum();
    if corners.is_empty() || !(total > 0.0) {
        return Vec::new();
    }
    // Walk the triangles by cumulative area; the k-th seed sits at (k + 0.5) / count of the total.
    let mut out = Vec::with_capacity(count);
    let (mut acc, mut i) = (0.0, 0);
    for k in 0..count {
        let target = (k as f64 + 0.5) / count as f64 * total;
        while i + 1 < corners.len() && acc + corners[i].4 < target {
            acc += corners[i].4;
            i += 1;
        }
        let (a, b, c, n, area) = corners[i];
        // Position inside the triangle from the leftover fraction and a golden-ratio offset.
        let u = ((target - acc) / area).clamp(0.0, 1.0);
        let v = (k as f64 * 0.618_033_988_75).fract();
        let (u, v) = if u + v > 1.0 { (1.0 - u, 1.0 - v) } else { (u, v) };
        let mut q = [0.0; 3];
        for d in 0..3 {
            q[d] = a[d] + u * (b[d] - a[d]) + v * (c[d] - a[d]) + sign * SEED_OFFSET_CELLS * cell * n[d];
        }
        out.push(Vec3::new(q[0], q[1], q[2]));
    }
    out
}

/// Seeds in a disc around a picked point (millimetres in, metres-unit out), 1.5 cells off the
/// surface along `normal` times `sign`.
pub fn point_patch(position_mm: [f64; 3], normal: [f64; 3], count: usize, cell: f64, sign: f64) -> Vec<Vec3> {
    let Some(n) = unit(normal) else { return Vec::new() };
    let centre = fieldcraft_model::units::geometry_point(position_mm);
    let helper = if n[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let Some(u) = unit(cross(n, helper)) else { return Vec::new() };
    let v = cross(n, u);
    let radius = POINT_RADIUS_CELLS * cell;
    (0..count)
        .map(|k| {
            // A sunflower spiral: even over the disc, the first seed at the point itself.
            let r = radius * ((k as f64 + 0.5) / count as f64).sqrt();
            let a = k as f64 * 2.399_963_229_728_653;
            let mut q = [0.0; 3];
            for d in 0..3 {
                q[d] = centre[d] + r * a.cos() * u[d] + r * a.sin() * v[d] + sign * SEED_OFFSET_CELLS * cell * n[d];
            }
            Vec3::new(q[0], q[1], q[2])
        })
        .collect()
}

/// The solved flow, kept after the solve (about 17 bytes a cell).
pub struct Kept {
    pub grid: CellGrid,
    /// Per cell, m/s.
    pub velocity: Vec<[f32; 3]>,
    /// Per cell, the pressure coefficient against the free stream.
    pub cp: Vec<f32>,
    /// Per cell, inside the body (or otherwise not fluid).
    pub solid: Vec<bool>,
    /// The axis the stream runs along, and whether toward its high end.
    pub axis: usize,
    pub forward: bool,
    /// The fluid is inside the body picked from (a duct): picked seeds go along `-normal`.
    pub inside: bool,
}

fn percentile_symmetric(values: &mut [f64]) -> f64 {
    values.iter_mut().for_each(|v| *v = v.abs());
    values.sort_by(f64::total_cmp);
    values.get(values.len() * 95 / 100).copied().unwrap_or(1.0).max(1e-9)
}

impl Kept {
    /// Streamlines from the inlet face as an overlay set on `body`'s mesh `revision`.
    pub fn trace(&self, body: &str, revision: u64, settings: &Settings) -> Result<Set, String> {
        let count = settings.count.clamp(1, MAX_COUNT);
        self.trace_from(body, revision, settings, face_seeds(&self.grid, &self.solid, self.axis, !self.forward, count))
    }

    /// The side of a picked surface the seeds start on: +1 along `+normal`, -1 for a duct.
    pub fn seed_sign(&self) -> f64 {
        if self.inside { -1.0 } else { 1.0 }
    }

    /// Streamlines from `seeds` (in the solver's units).
    pub fn trace_from(&self, body: &str, revision: u64, settings: &Settings, seeds: Vec<Vec3>) -> Result<Set, String> {
        if seeds.is_empty() {
            return Err("there is nothing to start from: pick a face or a point on the body".into());
        }
        // A line may wander a few box lengths; steps are half a cell.
        let steps = (self.grid.cells.iter().sum::<usize>() * 4).clamp(200, 20_000);
        let traced = streamlines(&self.grid, &self.velocity, &self.solid, &seeds, steps);
        if traced.is_empty() {
            return Err("no streamline could start: the flow at the inlet is at rest".into());
        }
        let mut lines = Vec::new();
        let mut total = 0;
        let (mut fastest, mut cps) = (0.0_f64, Vec::new());
        for sl in &traced {
            let keep: Vec<usize> = (0..sl.points.len()).filter(|i| i % STRIDE == 0 || *i + 1 == sl.points.len()).collect();
            if keep.len() < 2 {
                continue;
            }
            if total + keep.len() > MAX_POINTS {
                break;
            }
            total += keep.len();
            let at = |i: &usize| sl.points.get(*i).copied().unwrap_or(Vec3::ZERO);
            let mut points = Vec::with_capacity(keep.len() * 3);
            let mut speed = Vec::with_capacity(keep.len());
            let mut pressure = Vec::with_capacity(keep.len());
            for i in &keep {
                let p = at(i);
                points.extend([to_geometry_length(p.x), to_geometry_length(p.y), to_geometry_length(p.z)]);
                let s = sl.speed.get(*i).copied().filter(|s| s.is_finite());
                fastest = fastest.max(s.unwrap_or(0.0));
                speed.push(s);
                let cp =
                    sample_with(&self.grid, |c| self.cp.get(c).copied().filter(|_| !self.solid.get(c).copied().unwrap_or(true)).map(f64::from), p);
                let cp = cp.is_finite().then_some(cp);
                if let Some(v) = cp {
                    cps.push(v);
                }
                pressure.push(cp);
            }
            lines.push(Polyline {
                points,
                fields: vec![PointField { name: "speed".into(), values: speed }, PointField { name: "pressure".into(), values: pressure }],
            });
        }
        if lines.is_empty() {
            return Err("the streamlines were too short to draw".into());
        }
        let span = percentile_symmetric(&mut cps);
        let set = Set {
            id: SET_ID.into(),
            body: body.into(),
            revision,
            title: "Streamlines".into(),
            fields: vec![
                FieldInfo { name: "speed".into(), title: "Speed".into(), unit: "m/s".into(), low: 0.0, high: fastest.max(1e-9) },
                FieldInfo { name: "pressure".into(), title: "Pressure coefficient Cp".into(), unit: String::new(), low: -span, high: span },
            ],
            color_by: settings.colour.key().into(),
            legend: Legend::Shared,
            lines,
            glyphs: Vec::new(),
        };
        set.check()?;
        Ok(set)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A box of 24 x 12 x 12 cells of 5 mm with a uniform 2 m/s stream along +x, a block of solid
    /// cells in the middle, and a pressure coefficient that rises along x.
    pub(crate) fn uniform() -> Kept {
        let grid = CellGrid { origin: [0.0; 3], spacing: 0.005, cells: [24, 12, 12] };
        let n = 24 * 12 * 12;
        let mut solid = vec![false; n];
        for k in 5..7 {
            for j in 5..7 {
                for i in 10..13 {
                    solid[i + 24 * (j + 12 * k)] = true;
                }
            }
        }
        let cp = (0..n).map(|c| (c % 24) as f32 / 24.0 - 0.5).collect();
        Kept { grid, velocity: vec![[2.0, 0.0, 0.0]; n], cp, solid, axis: 0, forward: true, inside: false }
    }

    #[test]
    fn streamlines_follow_a_uniform_stream_and_make_a_valid_overlay() {
        let kept = uniform();
        let set = kept.trace("Pod", 7, &Settings { count: 32, ..Settings::default() }).unwrap();
        assert_eq!((set.id.as_str(), set.body.as_str(), set.revision, set.legend), ("streamlines", "Pod", 7, Legend::Shared));
        assert_eq!(set.check(), Ok(()));
        assert!(!set.lines.is_empty() && set.lines.len() <= 32);
        for line in &set.lines {
            let p = line.points.as_chunks::<3>().0;
            // Straight along +x: y and z never move (mm), x only increases.
            assert!(p.iter().all(|q| (q[1] - p[0][1]).abs() < 1e-6 && (q[2] - p[0][2]).abs() < 1e-6), "{p:?}");
            assert!(p.windows(2).all(|w| w[1][0] > w[0][0]));
            let speed = &line.fields[0].values;
            // The solid cells are at rest in the interpolation, so lines beside the block slow a little.
            assert!((speed[0].unwrap() - 2.0).abs() < 1e-4 && speed.iter().flatten().all(|s| *s <= 2.0001));
            assert_eq!(speed.len(), p.len());
        }
        assert!((set.fields[0].high - 2.0).abs() < 1e-4);
        // The JSON round trip is the wire message.
        let json = serde_json::to_value(&set).unwrap();
        assert!(json["lines"][0]["fields"][0]["values"].is_array() && json["color_by"] == "speed" && json["legend"] == "shared");
        assert_eq!(serde_json::from_value::<Set>(json).unwrap(), set);
    }

    #[test]
    fn colour_by_pressure_and_the_caps() {
        let kept = uniform();
        let set = kept.trace("Pod", 1, &Settings { colour: Colour::Pressure, count: 10_000, show: true, seed: Seed::Inlet }).unwrap();
        assert_eq!(set.color_by, "pressure");
        assert!(set.lines.len() <= MAX_COUNT);
        let points: usize = set.lines.iter().map(|l| l.points.len() / 3).sum();
        assert!(points <= MAX_POINTS);
        // Cp rises along x: the last value of a line is above its first.
        let cp = &set.lines[0].fields[1].values;
        assert!(cp.last().unwrap().unwrap() > cp[0].unwrap());
    }

    #[test]
    fn a_duct_seeds_inside_and_a_body_outside_the_picked_surface() {
        // A 10 x 10 mm square face at x = 0 (mm), normal -x (outward of a body filling x > 0).
        let body = craft_addin::craft_channel::design::Body {
            name: "B".into(),
            revision: 1,
            positions: vec![0.0, 0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 10.0, 10.0, 0.0, 0.0, 10.0],
            normals: [-1.0, 0.0, 0.0].repeat(4),
            triangles: vec![0, 1, 2, 0, 2, 3],
            tri_face: vec![0, 0],
            faces: vec![craft_addin::craft_channel::design::Face { name: "x0".into(), plane_normal: None }],
        };
        let cell = 0.001;
        // Triangle winding (0,1,2) in the y-z plane has normal +x here: the sign picks the side.
        let up = face_patch(&body, 0, 20, cell, 1.0);
        let down = face_patch(&body, 0, 20, cell, -1.0);
        assert_eq!((up.len(), down.len()), (20, 20));
        assert!(up.iter().all(|p| (p.x - 0.0015).abs() < 1e-9) && down.iter().all(|p| (p.x + 0.0015).abs() < 1e-9));
        assert!(up.iter().all(|p| p.y >= -1e-9 && p.y <= 0.0101 && p.z >= -1e-9 && p.z <= 0.0101));
        assert!(face_patch(&body, 5, 20, cell, 1.0).is_empty());
        let disc = point_patch([5.0, 5.0, 5.0], [0.0, 0.0, 1.0], 12, cell, 1.0);
        assert_eq!(disc.len(), 12);
        assert!(disc.iter().all(|p| (p.z - (0.005 + 0.0015)).abs() < 1e-9));
        assert!(disc.iter().all(|p| ((p.x - 0.005).powi(2) + (p.y - 0.005).powi(2)).sqrt() <= 0.003 + 1e-9));
        assert!(point_patch([0.0; 3], [0.0; 3], 4, cell, 1.0).is_empty());
    }

    #[test]
    fn a_flow_at_rest_has_no_streamlines() {
        let mut kept = uniform();
        kept.velocity.iter_mut().for_each(|v| *v = [0.0; 3]);
        assert!(kept.trace("Pod", 1, &Settings::default()).unwrap_err().contains("at rest"));
    }

    #[test]
    fn a_stream_toward_the_low_end_is_seeded_at_the_other_face() {
        let mut kept = uniform();
        kept.velocity.iter_mut().for_each(|v| *v = [-2.0, 0.0, 0.0]);
        kept.forward = false;
        let set = kept.trace("Pod", 1, &Settings::default()).unwrap();
        let first = set.lines[0].points[0];
        assert!(first > 100.0, "starts near the high-x face (mm): {first}");
    }
}
