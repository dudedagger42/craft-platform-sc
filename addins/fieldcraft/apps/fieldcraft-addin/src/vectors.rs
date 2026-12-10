//! Vector arrows over a result, drawn by the host as `overlay@0` glyphs: the air's velocity just
//! off the body's surface (airflow), or the displacement at the mesh vertices (stress).

use craft_addin::craft_channel::design::Body;
use craft_addin::craft_channel::overlay::{FieldInfo, GlyphSet, Legend, PointField, Set, Shape};
use fieldcraft_model::units::to_geometry_length;

use crate::streamlines::Kept;

pub const SET_ID: &str = "vectors";
pub const DEFAULT_DENSITY: usize = 1500;
pub const MIN_DENSITY: usize = 100;
pub const MAX_DENSITY: usize = 20_000;
/// The longest arrow, in cells of the airflow lattice.
const LONGEST_CELLS: f64 = 3.0;
/// The longest stress arrow, as a fraction of the body's diagonal.
const LONGEST_DIAGONAL: f64 = 0.06;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    pub show: bool,
    pub density: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { show: false, density: DEFAULT_DENSITY }
    }
}

fn norm(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Keeps about `density` of `n` indices, evenly spread.
fn thin(n: usize, density: usize) -> impl Iterator<Item = usize> {
    let step = n.div_ceil(density.clamp(MIN_DENSITY, MAX_DENSITY)).max(1);
    (0..n).step_by(step)
}

fn set(body: &str, revision: u64, title: &str, name: &str, unit: &str, high: f64, glyphs: GlyphSet) -> Result<Set, String> {
    let s = Set {
        id: SET_ID.into(),
        body: body.into(),
        revision,
        title: title.into(),
        fields: vec![FieldInfo { name: name.into(), title: title.into(), unit: unit.into(), low: 0.0, high: high.max(1e-12) }],
        color_by: name.into(),
        legend: Legend::Shared,
        lines: Vec::new(),
        glyphs: vec![glyphs],
    };
    s.check()?;
    Ok(s)
}

/// The airflow on the body's surface: one arrow per fluid cell that touches the body, thinned to
/// the density, pointing along the velocity there and coloured by its speed.
pub fn surface_velocity(kept: &Kept, body: &str, revision: u64, settings: &Settings) -> Result<Set, String> {
    let grid = &kept.grid;
    let n = grid.cell_count().ok_or("the lattice is empty")?;
    let [nx, ny, nz] = grid.cells;
    let touches = |c: usize| {
        let [i, j, k] = grid.coords(c);
        let at = |i: usize, j: usize, k: usize| kept.solid.get(i + nx * (j + ny * k)).copied().unwrap_or(false);
        (i > 0 && at(i - 1, j, k))
            || (i + 1 < nx && at(i + 1, j, k))
            || (j > 0 && at(i, j - 1, k))
            || (j + 1 < ny && at(i, j + 1, k))
            || (k > 0 && at(i, j, k - 1))
            || (k + 1 < nz && at(i, j, k + 1))
    };
    let cells: Vec<usize> = (0..n).filter(|c| !kept.solid.get(*c).copied().unwrap_or(true) && touches(*c)).collect();
    if cells.is_empty() {
        return Err("no air touches the body".into());
    }
    let (mut positions, mut directions, mut speed) = (Vec::new(), Vec::new(), Vec::new());
    for i in thin(cells.len(), settings.density) {
        let c = cells[i];
        let u = kept.velocity.get(c).map_or([0.0; 3], |u| u.map(f64::from));
        let p = grid.centre(grid.coords(c));
        positions.extend([to_geometry_length(p.x), to_geometry_length(p.y), to_geometry_length(p.z)]);
        directions.extend(u);
        speed.push(Some(norm(u)));
    }
    let fastest = speed.iter().flatten().fold(0.0_f64, |a, b| a.max(*b));
    if fastest <= 1e-12 {
        return Err("the air at the surface is at rest".into());
    }
    // Millimetres per m/s: the fastest arrow is a few cells long.
    let scale = LONGEST_CELLS * to_geometry_length(grid.spacing) / fastest;
    let glyphs =
        GlyphSet { shape: Shape::Arrow, positions, directions, scale: Some(scale), fields: vec![PointField { name: "speed".into(), values: speed }] };
    set(body, revision, "Surface velocity", "speed", "m/s", fastest, glyphs)
}

/// The displacement at the mesh vertices (`displacement` in mm, one per host position), thinned.
pub fn displacement(body: &Body, vectors: &[Option<[f32; 3]>], revision: u64, settings: &Settings) -> Result<Set, String> {
    let pos = body.positions.as_chunks::<3>().0;
    let ids: Vec<usize> = (0..pos.len().min(vectors.len())).filter(|i| vectors[*i].is_some_and(|u| u.iter().all(|x| x.is_finite()))).collect();
    if ids.is_empty() {
        return Err("the result has no displacement to draw".into());
    }
    let (mut positions, mut directions, mut mag) = (Vec::new(), Vec::new(), Vec::new());
    for k in thin(ids.len(), settings.density) {
        let i = ids[k];
        let u = vectors[i].map_or([0.0; 3], |u| u.map(f64::from));
        positions.extend(pos[i].map(f64::from));
        directions.extend(u);
        mag.push(Some(norm(u)));
    }
    let biggest = mag.iter().flatten().fold(0.0_f64, |a, b| a.max(*b));
    if biggest <= 1e-12 {
        return Err("the part does not move".into());
    }
    let diagonal = crate::field::diagonal(&body.positions.as_chunks::<3>().0.iter().map(|p| p.map(f64::from)).collect::<Vec<_>>());
    let scale = LONGEST_DIAGONAL * diagonal / biggest;
    let glyphs = GlyphSet {
        shape: Shape::Arrow,
        positions,
        directions,
        scale: Some(scale),
        fields: vec![PointField { name: "displacement".into(), values: mag }],
    };
    set(&body.name, revision, "Displacement", "displacement", "mm", biggest, glyphs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streamlines::tests::uniform;

    #[test]
    fn the_surface_arrows_touch_the_block_and_follow_the_stream() {
        let kept = uniform();
        let s = surface_velocity(&kept, "Pod", 3, &Settings { show: true, density: MAX_DENSITY }).unwrap();
        assert_eq!((s.id.as_str(), s.revision, s.lines.len()), ("vectors", 3, 0));
        let g = &s.glyphs[0];
        // The 3 x 2 x 2 block has a ring of touching fluid cells, every one at the 2 m/s stream.
        let count = g.positions.len() / 3;
        assert!((20..=60).contains(&count), "{count}");
        assert!(g.directions.as_chunks::<3>().0.iter().all(|d| d[0] == 2.0 && d[1] == 0.0));
        assert!(g.scale.unwrap() > 0.0);
        // Thinning keeps at most the density (never below the row's minimum).
        assert_eq!(thin(50, 1).count(), 50);
        assert!(thin(10_000, 1000).count() <= 1000 && thin(10_000, 1000).count() > 500);
    }

    #[test]
    fn displacement_arrows_carry_the_vector_and_a_magnitude_field() {
        let body = Body {
            name: "Bar".into(),
            revision: 1,
            positions: vec![0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 10.0, 10.0, 0.0],
            normals: vec![0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0],
            triangles: vec![0, 1, 2],
            tri_face: vec![0],
            faces: vec![craft_addin::craft_channel::design::Face { name: "top".into(), plane_normal: None }],
        };
        let vs = vec![Some([0.0, 0.0, 0.0]), Some([0.0, 0.0, -0.3]), None];
        let s = displacement(&body, &vs, 1, &Settings { show: true, density: MAX_DENSITY }).unwrap();
        let g = &s.glyphs[0];
        assert_eq!(g.positions.len(), 6);
        assert_eq!(g.directions[5], -0.3_f32 as f64);
        assert!((s.fields[0].high - 0.3).abs() < 1e-6);
        assert!(displacement(&body, &[None, None, None], 1, &Settings::default()).is_err());
    }
}
