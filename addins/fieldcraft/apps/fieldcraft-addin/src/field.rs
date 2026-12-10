//! Moving a result from the points a solver sampled to the positions of the host's mesh, and
//! the host's mesh into the solver's units.

use craft_addin::craft_channel::design::Body;
use fieldcraft_model::units::{geometry_length, geometry_point};

/// The body's positions in SI.
pub fn positions_si(body: &Body) -> Vec<[f64; 3]> {
    body.positions.as_chunks::<3>().0.iter().map(|p| geometry_point([p[0], p[1], p[2]])).collect()
}

pub fn normals(body: &Body) -> Vec<[f64; 3]> {
    body.normals.as_chunks::<3>().0.iter().map(|n| [f64::from(n[0]), f64::from(n[1]), f64::from(n[2])]).collect()
}

pub fn triangles(body: &Body) -> Vec<[u32; 3]> {
    body.triangles.as_chunks::<3>().0.iter().map(|t| [t[0], t[1], t[2]]).collect()
}

/// The weld distance of the host's display mesh (each face has its own copy of the positions on
/// its edges): far below any feature, far above round-off.
pub fn weld_si() -> f64 {
    geometry_length(1e-4)
}

/// Lower and upper corners.
pub fn bounds(points: &[[f64; 3]]) -> ([f64; 3], [f64; 3]) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in points {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    (lo, hi)
}

pub fn diagonal(points: &[[f64; 3]]) -> f64 {
    let (lo, hi) = bounds(points);
    ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt()
}

/// For every query, the index of the nearest of `points` (a uniform grid of buckets, searched
/// ring by ring). `None` only when `points` is empty.
pub fn nearest(points: &[[f64; 3]], queries: &[[f64; 3]]) -> Vec<Option<usize>> {
    if points.is_empty() {
        return vec![None; queries.len()];
    }
    let (lo, hi) = bounds(points);
    let extent = (0..3).map(|a| hi[a] - lo[a]).fold(0.0_f64, f64::max).max(1e-12);
    let per_axis = ((points.len() as f64).cbrt().ceil() as usize).clamp(1, 128);
    let size = extent / per_axis as f64;
    let dims: [usize; 3] = std::array::from_fn(|a| (((hi[a] - lo[a]) / size).floor() as usize + 1).min(per_axis + 1));
    let key = |p: &[f64; 3]| -> [usize; 3] { std::array::from_fn(|a| (((p[a] - lo[a]) / size).floor().max(0.0) as usize).min(dims[a] - 1)) };
    let index = |k: [usize; 3]| (k[2] * dims[1] + k[1]) * dims[0] + k[0];
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); dims[0] * dims[1] * dims[2]];
    for (i, p) in points.iter().enumerate() {
        if let Some(b) = buckets.get_mut(index(key(p))) {
            b.push(i);
        }
    }
    let dist2 = |a: &[f64; 3], b: &[f64; 3]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
    let max_ring = dims.iter().copied().max().unwrap_or(1);
    queries
        .iter()
        .map(|q| {
            let c = key(q);
            let mut best: Option<(f64, usize)> = None;
            for ring in 0..=max_ring {
                // Once a point is found, one more ring settles it: nothing beyond is nearer.
                if let Some((d, _)) = best
                    && d.sqrt() < (ring.saturating_sub(1)) as f64 * size
                {
                    break;
                }
                let r = ring as isize;
                for dz in -r..=r {
                    for dy in -r..=r {
                        for dx in -r..=r {
                            if dx.abs().max(dy.abs()).max(dz.abs()) != r {
                                continue;
                            }
                            let k = [c[0] as isize + dx, c[1] as isize + dy, c[2] as isize + dz];
                            if k.iter().zip(&dims).any(|(&v, &d)| v < 0 || v >= d as isize) {
                                continue;
                            }
                            let Some(bucket) = buckets.get(index([k[0] as usize, k[1] as usize, k[2] as usize])) else { continue };
                            for &i in bucket {
                                let Some(p) = points.get(i) else { continue };
                                let d = dist2(p, q);
                                if best.is_none_or(|(bd, _)| d < bd) {
                                    best = Some((d, i));
                                }
                            }
                        }
                    }
                }
            }
            best.map(|(_, i)| i)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_matches_brute_force() {
        let mut seed = 7u64;
        let mut rnd = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64) / ((1u64 << 53) as f64)
        };
        let points: Vec<[f64; 3]> = (0..2000).map(|_| [rnd(), rnd() * 0.3, rnd() * 5.0]).collect();
        let queries: Vec<[f64; 3]> = (0..300).map(|_| [rnd() * 1.4 - 0.2, rnd(), rnd() * 6.0 - 0.5]).collect();
        let got = nearest(&points, &queries);
        for (q, g) in queries.iter().zip(got) {
            let d = |p: &[f64; 3]| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2);
            let best = points.iter().map(d).fold(f64::INFINITY, f64::min);
            assert_eq!(d(&points[g.unwrap()]), best);
        }
        assert_eq!(nearest(&[], &queries[..2]), vec![None, None]);
    }
}
