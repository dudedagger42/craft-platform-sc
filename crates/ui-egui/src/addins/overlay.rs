//! An add-in's `overlay@0` sets (result polylines and arrows) as the viewport draws them.
//!
//! The viewport has one colour per line, so a polyline whose values vary along it is drawn as
//! runs: consecutive segments in the same colour-ramp bucket make one line. A set is held as the
//! lines it draws (computed once when it arrives): at most [`MAX_LINES`] per set, by coarsening
//! the ramp's buckets and then dropping points. The colour ramp is the curvature colours' (the
//! one the `values` legend draws).

use craft_addin_host::craft_channel::overlay::{FieldInfo, Legend, Set, Shape};

/// Most lines one set draws, polyline runs and glyph strokes together.
pub(crate) const MAX_LINES: usize = 20_000;
/// Most segments one set draws, however few runs they make.
pub(crate) const MAX_SEGMENTS: usize = 200_000;
/// The ramp's buckets, finest first; a set over the cap tries each in turn.
const BUCKETS: [usize; 4] = [32, 16, 8, 4];
/// Lines the glyphs may take of a set's [`MAX_LINES`].
const GLYPH_LINES: usize = 15_000;
/// A glyph the set gives no scale for is this fraction of the body's diagonal at its longest.
const AUTO_LENGTH: f64 = 0.04;
/// No glyph is longer than this fraction of the body's diagonal.
const MAX_LENGTH: f64 = 0.06;
/// How wide overlay lines are drawn, in pixels.
pub(crate) const WIDTH: f32 = 1.5;
/// A value the field does not have draws in this grey.
pub(crate) const NO_VALUE: [u8; 3] = [140, 140, 140];

/// One drawn line: a run of points in one colour (`t` on the ramp, `None` for no value).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Run {
    pub points: Vec<[f32; 3]>,
    pub t: Option<f32>,
}

/// A shown set: where it came from, the lines it draws and what its legend needs.
pub(crate) struct Overlay {
    pub addin: String,
    pub set: Set,
    /// The mesh the set was computed on: the set is dropped when the body's mesh is another.
    pub mesh: std::sync::Arc<solidcraft_engine::geom::Mesh>,
    pub runs: Vec<Run>,
    /// Bumped by the host each time a set is shown or removed.
    pub generation: u64,
}

/// The colour of position `t` (0 to 1) on the ramp: flat's colour, the middle one, tight's.
pub(crate) fn ramp(t: f32) -> [f32; 3] {
    let ramp = solidcraft_theme::Tokens::get().analysis.curvature;
    let t = t.clamp(0.0, 1.0);
    let (a, b, u) = if t < 0.5 { (ramp[0], ramp[1], t * 2.0) } else { (ramp[1], ramp[2], t * 2.0 - 1.0) };
    [a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u, a[2] + (b[2] - a[2]) * u]
}

/// The colour a run draws in.
pub(crate) fn colour(t: Option<f32>) -> [u8; 3] {
    match t {
        Some(t) => ramp(t).map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8),
        None => NO_VALUE,
    }
}

fn f32s(p: &[f64]) -> [f32; 3] {
    [p.first().copied().unwrap_or(0.0) as f32, p.get(1).copied().unwrap_or(0.0) as f32, p.get(2).copied().unwrap_or(0.0) as f32]
}

/// Where `v` falls on a ramp of `buckets` steps over `info`'s ends.
fn bucket_t(v: Option<f64>, info: &FieldInfo, buckets: usize) -> Option<f32> {
    let v = v?;
    let span = info.high - info.low;
    let t = if span > 0.0 { ((v - info.low) / span).clamp(0.0, 1.0) } else { 0.5 };
    let steps = (buckets - 1).max(1) as f64;
    Some(((t * steps).round() / steps) as f32)
}

/// One polyline as runs: every `stride`th point (and the last), a run per stretch of equal bucket.
fn line_runs(points: &[f64], values: &[Option<f64>], info: &FieldInfo, buckets: usize, stride: usize, out: &mut Vec<Run>) -> usize {
    let n = points.len() / 3;
    let keep: Vec<usize> = (0..n).filter(|i| i % stride == 0 || *i + 1 == n).collect();
    let mut segments = 0;
    let mut current: Option<Run> = None;
    for w in keep.windows(2) {
        let (Some(&a), Some(&b)) = (w.first(), w.get(1)) else { continue };
        let va = values.get(a).copied().flatten();
        let vb = values.get(b).copied().flatten();
        let v = match (va, vb) {
            (Some(x), Some(y)) => Some(0.5 * (x + y)),
            (x, y) => x.or(y),
        };
        let t = bucket_t(v, info, buckets);
        let (pa, pb) = (f32s(points.get(a * 3..).unwrap_or(&[])), f32s(points.get(b * 3..).unwrap_or(&[])));
        segments += 1;
        match current.as_mut().filter(|r| r.t == t) {
            Some(run) => run.points.push(pb),
            None => {
                out.extend(current.take());
                current = Some(Run { points: vec![pa, pb], t });
            }
        }
    }
    out.extend(current);
    segments
}

fn unit(v: [f64; 3]) -> Option<([f64; 3], f64)> {
    let m = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (m.is_finite() && m > 0.0).then(|| ([v[0] / m, v[1] / m, v[2] / m], m))
}

/// Any unit vector square to `u`.
fn square_to(u: [f64; 3]) -> [f64; 3] {
    let pick = if u[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let c = [u[1] * pick[2] - u[2] * pick[1], u[2] * pick[0] - u[0] * pick[2], u[0] * pick[1] - u[1] * pick[0]];
    unit(c).map_or([0.0, 0.0, 1.0], |(v, _)| v)
}

fn at(p: [f64; 3], u: [f64; 3], a: f64, n: [f64; 3], b: f64) -> [f32; 3] {
    [(p[0] + u[0] * a + n[0] * b) as f32, (p[1] + u[1] * a + n[1] * b) as f32, (p[2] + u[2] * a + n[2] * b) as f32]
}

/// The strokes of the set's glyphs, each a line of its own: an arrow is a shaft and two barbs, a
/// cone its apex to four points of its base. Some glyphs are dropped to stay in [`GLYPH_LINES`].
fn glyph_runs(set: &Set, info: &FieldInfo, diag: f64, out: &mut Vec<Run>) -> bool {
    let strokes = |shape: Shape| if shape == Shape::Arrow { 3 } else { 4 };
    let total: usize = set.glyphs.iter().map(|g| g.positions.len() / 3 * strokes(g.shape)).sum();
    let stride = total.div_ceil(GLYPH_LINES).max(1);
    for g in &set.glyphs {
        let values = g.fields.iter().find(|f| f.name == set.color_by).map(|f| f.values.as_slice()).unwrap_or(&[]);
        let longest = g.directions.as_chunks::<3>().0.iter().filter_map(|d| unit([d[0], d[1], d[2]]).map(|(_, m)| m)).fold(0.0_f64, f64::max);
        // Millimetres per unit of direction length: the set's own, or the longest at AUTO_LENGTH.
        let scale = g.scale.unwrap_or(if longest > 0.0 { AUTO_LENGTH * diag / longest } else { 0.0 });
        for (i, (p, d)) in g.positions.as_chunks::<3>().0.iter().zip(g.directions.as_chunks::<3>().0.iter()).enumerate() {
            if i % stride != 0 {
                continue;
            }
            let Some((u, m)) = unit([d[0], d[1], d[2]]) else { continue };
            let length = (scale * m).min(MAX_LENGTH * diag);
            let p = [p[0], p[1], p[2]];
            let t = bucket_t(values.get(i).copied().flatten(), info, BUCKETS[0]);
            let n = square_to(u);
            let m2 = [u[1] * n[2] - u[2] * n[1], u[2] * n[0] - u[0] * n[2], u[0] * n[1] - u[1] * n[0]];
            let mut stroke = |a: [f32; 3], b: [f32; 3]| out.push(Run { points: vec![a, b], t });
            match g.shape {
                Shape::Arrow => {
                    let tip = at(p, u, length, n, 0.0);
                    stroke(at(p, u, 0.0, n, 0.0), tip);
                    for s in [1.0, -1.0] {
                        stroke(tip, at(p, u, length * 0.75, n, s * length * 0.12));
                    }
                }
                Shape::Cone => {
                    let tip = at(p, u, length, n, 0.0);
                    let r = length * 0.12;
                    for (a, b) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                        let rim = std::array::from_fn(|k| (p[k] + n[k] * a * r + m2[k] * b * r) as f32);
                        stroke(tip, rim);
                    }
                }
            }
        }
    }
    stride > 1
}

/// The lines a set draws, within the caps, and whether points were dropped to fit them. `diag` is
/// the body's diagonal in millimetres (the glyphs' length scale).
pub(crate) fn lines_of(set: &Set, diag: f64) -> (Vec<Run>, bool) {
    let Some(info) = set.fields.iter().find(|f| f.name == set.color_by) else { return (Vec::new(), false) };
    let mut glyphs = Vec::new();
    let mut decimated = glyph_runs(set, info, diag, &mut glyphs);
    let longest = set.lines.iter().map(|l| l.points.len() / 3).max().unwrap_or(2).max(2);
    // Finest first: every bucket level at every point, then coarser in points, until it fits.
    let mut stride = 1;
    loop {
        for buckets in BUCKETS {
            let mut runs = Vec::new();
            let mut segments = glyphs.len();
            for line in &set.lines {
                let values = line.fields.iter().find(|f| f.name == set.color_by).map(|f| f.values.as_slice()).unwrap_or(&[]);
                segments += line_runs(&line.points, values, info, buckets, stride, &mut runs);
            }
            if runs.len() + glyphs.len() <= MAX_LINES && segments <= MAX_SEGMENTS {
                decimated |= stride > 1;
                runs.extend(glyphs);
                return (runs, decimated);
            }
        }
        if stride >= longest {
            // One segment per polyline cannot be over: the schema bounds the polylines.
            decimated = true;
            glyphs.truncate(MAX_LINES / 2);
            stride = longest;
            let mut runs = Vec::new();
            for line in &set.lines {
                let values = line.fields.iter().find(|f| f.name == set.color_by).map(|f| f.values.as_slice()).unwrap_or(&[]);
                line_runs(&line.points, values, info, BUCKETS[3], stride, &mut runs);
            }
            runs.truncate(MAX_LINES - glyphs.len());
            runs.extend(glyphs);
            return (runs, decimated);
        }
        stride *= 2;
    }
}

/// One legend as drawn: the title, the unit, the ends of the ramp.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LegendRow {
    pub title: String,
    pub unit: String,
    pub low: f64,
    pub high: f64,
}

/// The legends of the shown sets: each `Own` set's, and one per field name and unit for the
/// `Shared` ones, over the ends of all of them.
pub(crate) fn legends<'a>(sets: impl IntoIterator<Item = &'a Set>) -> Vec<LegendRow> {
    let mut rows: Vec<(Option<(String, String)>, LegendRow)> = Vec::new();
    for set in sets {
        let Some(f) = set.fields.iter().find(|f| f.name == set.color_by) else { continue };
        match set.legend {
            Legend::Own => {
                rows.push((None, LegendRow { title: format!("{}: {}", set.title, f.title), unit: f.unit.clone(), low: f.low, high: f.high }))
            }
            Legend::Shared => {
                let key = (f.name.clone(), f.unit.clone());
                match rows.iter_mut().find(|(k, _)| k.as_ref() == Some(&key)) {
                    Some((_, row)) => {
                        row.low = row.low.min(f.low);
                        row.high = row.high.max(f.high);
                    }
                    None => rows.push((Some(key), LegendRow { title: f.title.clone(), unit: f.unit.clone(), low: f.low, high: f.high })),
                }
            }
        }
    }
    rows.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// A set of polylines (points, values per point), field `speed` 0 to 10 m/s.
    pub(crate) fn set_json(id: &str, body: &str, revision: u64, lines: &[(Vec<[f64; 3]>, Vec<Option<f64>>)], legend: &str) -> Value {
        let lines: Vec<Value> = lines
            .iter()
            .map(|(p, v)| json!({"points": p.iter().flatten().collect::<Vec<_>>(), "fields": [{"name": "speed", "values": v}]}))
            .collect();
        json!({"id": id, "body": body, "revision": revision, "title": "Streamlines",
            "fields": [{"name": "speed", "title": "Speed", "unit": "m/s", "low": 0.0, "high": 10.0}],
            "color_by": "speed", "legend": legend, "lines": lines})
    }

    pub(crate) fn set_of(v: Value) -> Set {
        serde_json::from_value(v).unwrap()
    }

    fn row(n: usize, y: f64) -> Vec<[f64; 3]> {
        (0..n).map(|i| [i as f64 * 0.01, y, 0.0]).collect()
    }

    #[test]
    fn a_line_is_drawn_as_one_run_per_colour_bucket() {
        let v = [0.0, 0.0, 10.0, 10.0, 10.0].map(Some).to_vec();
        let (runs, decimated) = lines_of(&set_of(set_json("s", "B", 1, &[(row(5, 0.0), v)], "own")), 100.0);
        assert!(!decimated);
        // Segment values 0, 5, 10, 10: the ends of the ramp, the middle bucket, the ends again.
        let ts: Vec<_> = runs.iter().map(|r| r.t).collect();
        assert_eq!(ts, [Some(0.0), Some(16.0 / 31.0), Some(1.0)]);
        assert_eq!(runs.iter().map(|r| r.points.len()).collect::<Vec<_>>(), [2, 2, 3]);
        assert_eq!(colour(Some(0.0)), ramp(0.0).map(|c| (c * 255.0).round() as u8));
        assert_ne!(colour(Some(0.0)), colour(Some(1.0)));
    }

    #[test]
    fn a_missing_value_is_grey_and_a_neighbours_value_stands_in_for_it() {
        let v = vec![Some(0.0), None, None, Some(10.0)];
        let (runs, _) = lines_of(&set_of(set_json("s", "B", 1, &[(row(4, 0.0), v)], "own")), 100.0);
        let ts: Vec<_> = runs.iter().map(|r| r.t).collect();
        // (0, none) -> 0; (none, none) -> grey; (none, 10) -> 10.
        assert_eq!(ts, [Some(0.0), None, Some(1.0)]);
        assert_eq!(colour(None), NO_VALUE);
    }

    #[test]
    fn a_set_over_the_line_cap_coarsens_then_drops_points() {
        // 250 thousand points alternating between the ends of the ramp: a run per segment at any bucket count.
        let v: Vec<Option<f64>> = (0..250_000).map(|i| Some(if i % 2 == 0 { 0.0 } else { 10.0 })).collect();
        let (runs, decimated) = lines_of(&set_of(set_json("s", "B", 1, &[(row(250_000, 0.0), v)], "own")), 100.0);
        assert!(decimated, "points were dropped");
        assert!(runs.len() <= MAX_LINES, "{} lines", runs.len());
        assert!(!runs.is_empty() && runs.iter().all(|r| r.points.len() >= 2));
        // Many polylines too: 2000 of 100 alternating points each.
        let lines: Vec<_> = (0..2000).map(|k| (row(100, k as f64), (0..100).map(|i| Some(if i % 2 == 0 { 0.0 } else { 10.0 })).collect())).collect();
        let (runs, _) = lines_of(&set_of(set_json("s", "B", 1, &lines, "own")), 100.0);
        assert!(runs.len() <= MAX_LINES && runs.len() >= 2000 / 2, "{} lines", runs.len());
        // A smooth set under the caps is not touched.
        let smooth: Vec<Option<f64>> = (0..1000).map(|i| Some(i as f64 / 100.0)).collect();
        let (runs, decimated) = lines_of(&set_of(set_json("s", "B", 1, &[(row(1000, 0.0), smooth)], "own")), 100.0);
        assert!(!decimated && runs.len() <= 32 && runs.iter().map(|r| r.points.len() - 1).sum::<usize>() == 999);
    }

    #[test]
    fn glyphs_are_arrows_and_cones_within_the_body() {
        let mut set = set_json("g", "B", 1, &[], "own");
        set["glyphs"] = json!([
            {"shape": "arrow", "positions": [0.0, 0.0, 0.0, 10.0, 0.0, 0.0], "directions": [1.0, 0.0, 0.0, 0.0, 2.0, 0.0],
             "fields": [{"name": "speed", "values": [0.0, 10.0]}]},
            {"shape": "cone", "positions": [0.0, 5.0, 0.0], "directions": [0.0, 0.0, 1.0], "scale": 1000.0,
             "fields": [{"name": "speed", "values": [5.0]}]}
        ]);
        let set = set_of(set);
        assert_eq!(set.check(), Ok(()));
        let (runs, _) = lines_of(&set, 100.0);
        // Two arrows of three strokes and a cone of four.
        assert_eq!(runs.len(), 3 + 3 + 4);
        let length = |r: &Run| {
            let (a, b) = (r.points[0], r.points[1]);
            ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt()
        };
        // Auto scale: the longest direction (2) is 4 % of the 100 mm diagonal, and the first half that.
        assert!((length(&runs[0]) - 2.0).abs() < 1e-4 && (length(&runs[3]) - 4.0).abs() < 1e-4, "{} {}", length(&runs[0]), length(&runs[3]));
        // The cone's own scale would be 1000 mm: held to 6 % of the diagonal.
        assert!(runs[6..].iter().all(|r| length(r) <= 0.06 * 100.0 * 1.1), "{:?}", runs[6..].iter().map(length).collect::<Vec<_>>());
        assert_eq!(runs[0].t, Some(0.0));
        assert_eq!(runs[3].t, Some(1.0));
    }

    #[test]
    fn shared_legends_merge_by_field_and_unit_and_own_ones_stand_alone() {
        let a = set_of(set_json("a", "B", 1, &[], "shared"));
        let mut b = set_json("b", "B", 1, &[], "shared");
        b["fields"][0]["high"] = json!(25.0);
        let b = set_of(b);
        let c = set_of(set_json("c", "B", 1, &[], "own"));
        let mut d = set_json("d", "B", 1, &[], "shared");
        d["fields"][0]["unit"] = json!("km/h");
        let d = set_of(d);
        let rows = legends([&a, &b, &c, &d]);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!((rows[0].title.as_str(), rows[0].unit.as_str(), rows[0].low, rows[0].high), ("Speed", "m/s", 0.0, 25.0));
        assert_eq!(rows[1].title, "Streamlines: Speed");
        assert_eq!(rows[2].unit, "km/h");
    }
}
