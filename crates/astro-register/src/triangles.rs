//! Triangle asterisms and their similarity invariants.
//!
//! Following Groth (1986, AJ 91, 1244), Valdes et al. (1995, PASP 107, 1119) and astroalign
//! (Beroiz, Cabral & Sanchez 2020, Astronomy & Computing 32, 100384): every star is joined with
//! its nearest neighbours, all triangles among each such group are formed, and each triangle is
//! described by the side ratios `(L1/L0, L2/L1)` with `L0 ≥ L1 ≥ L2`. The ratios are invariant
//! under translation, rotation and uniform scale, so matching triangles in invariant space
//! yields candidate star correspondences without knowing the transform.

use std::cmp::Ordering;

/// A triangle of star indices, with vertices ordered so that `v[k]` is opposite side `L_k`
/// (`L0 ≥ L1 ≥ L2`). Matched triangles therefore pair their vertices index by index.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Triangle {
    pub v: [usize; 3],
    /// `(L1/L0, L2/L1)`, both in `(0, 1]`.
    pub inv: [f64; 2],
    /// Orientation of `v0 → v1 → v2` (sign of the cross product). Preserved by rotations and
    /// scaling, flipped by mirror images, so it halves the false matches for unmirrored frames.
    pub ccw: bool,
}

/// Minimum `2·area / L0²` (the triangle's height over its longest side, relative to that side):
/// flatter triangles have an unreliable orientation and poorly constrained vertex order.
const MIN_FLATNESS: f64 = 0.02;

/// Builds the deduplicated triangles formed by each point and its `neighbours` nearest
/// neighbours (`C(neighbours + 1, 3)` per point). Triangles with a side shorter than
/// `min_side` or that are nearly collinear are dropped.
pub(crate) fn build(pts: &[(f64, f64)], neighbours: usize, min_side: f64) -> Vec<Triangle> {
    let n = pts.len();
    let k = neighbours.min(n.saturating_sub(1));
    if k < 2 {
        return Vec::new();
    }
    let d2 = |a: usize, b: usize| (pts[a].0 - pts[b].0).powi(2) + (pts[a].1 - pts[b].1).powi(2);
    let mut keys: Vec<[usize; 3]> = Vec::with_capacity(n * (k + 1) * k * (k - 1) / 6);
    let mut others: Vec<usize> = Vec::with_capacity(n);
    let mut group: Vec<usize> = Vec::with_capacity(k + 1);
    for i in 0..n {
        others.clear();
        others.extend((0..n).filter(|&j| j != i));
        let by_distance = |a: &usize, b: &usize| d2(i, *a).total_cmp(&d2(i, *b)).then(a.cmp(b));
        if others.len() > k {
            others.select_nth_unstable_by(k, by_distance);
        }
        group.clear();
        group.push(i);
        group.extend_from_slice(&others[..k]);
        for a in 0..group.len() {
            for b in a + 1..group.len() {
                for c in b + 1..group.len() {
                    let mut key = [group[a], group[b], group[c]];
                    key.sort_unstable();
                    keys.push(key);
                }
            }
        }
    }
    keys.sort_unstable();
    keys.dedup();
    keys.into_iter().filter_map(|key| make(pts, key, min_side)).collect()
}

fn make(pts: &[(f64, f64)], [a, b, c]: [usize; 3], min_side: f64) -> Option<Triangle> {
    let len = |i: usize, j: usize| (pts[i].0 - pts[j].0).hypot(pts[i].1 - pts[j].1);
    // (length of the side opposite the vertex, vertex)
    let mut sides = [(len(b, c), a), (len(a, c), b), (len(a, b), c)];
    sides.sort_by(|p, q| q.0.total_cmp(&p.0).then(p.1.cmp(&q.1)));
    let [(l0, v0), (l1, v1), (l2, v2)] = sides;
    if l2.is_nan() || l2 < min_side || !l0.is_finite() {
        return None;
    }
    let (p0, p1, p2) = (pts[v0], pts[v1], pts[v2]);
    let cross = (p1.0 - p0.0) * (p2.1 - p0.1) - (p1.1 - p0.1) * (p2.0 - p0.0);
    if cross.abs() < MIN_FLATNESS * l0 * l0 {
        return None;
    }
    Some(Triangle { v: [v0, v1, v2], inv: [l1 / l0, l2 / l1], ccw: cross > 0.0 })
}

/// All pairs `(reference triangle, frame triangle)` with the same orientation whose invariants
/// lie within Euclidean distance `eps`, sorted by increasing distance (ties by index, so the
/// order is deterministic). Uses a sorted sweep on the first invariant.
pub(crate) fn candidate_matches(reference: &[Triangle], frame: &[Triangle], eps: f64) -> Vec<(usize, usize)> {
    let mut order: Vec<usize> = (0..reference.len()).collect();
    order.sort_by(|&a, &b| reference[a].inv[0].total_cmp(&reference[b].inv[0]).then(a.cmp(&b)));
    let keys: Vec<f64> = order.iter().map(|&i| reference[i].inv[0]).collect();
    let mut out: Vec<(f64, usize, usize)> = Vec::new();
    for (fi, f) in frame.iter().enumerate() {
        let first = keys.partition_point(|&k| k < f.inv[0] - eps);
        for (&key, &ri) in keys[first..].iter().zip(&order[first..]) {
            if key > f.inv[0] + eps {
                break;
            }
            let r = &reference[ri];
            if r.ccw != f.ccw {
                continue;
            }
            let d = (r.inv[0] - f.inv[0]).hypot(r.inv[1] - f.inv[1]);
            if d <= eps {
                out.push((d, ri, fi));
            }
        }
    }
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal).then((a.1, a.2).cmp(&(b.1, b.2))));
    out.into_iter().map(|(_, r, f)| (r, f)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::geom::Transform;
    use astro_core::rng::Rng;

    fn random_points(n: usize, seed: u64) -> Vec<(f64, f64)> {
        let mut rng = Rng::new(seed);
        (0..n).map(|_| (rng.range(0.0, 1000.0), rng.range(0.0, 800.0))).collect()
    }

    #[test]
    fn invariants_survive_similarity_and_pair_vertices() {
        let pts = random_points(40, 3);
        let t = Transform::similarity(1.05, 2.0, 300.0, -40.0);
        let moved: Vec<_> = pts.iter().map(|p| t.apply(p.0, p.1)).collect();
        let a = build(&pts, 4, 3.0);
        let b = build(&moved, 4, 3.0);
        assert!(a.len() > 150, "{} triangles", a.len());
        // Same point indices in both lists, so identical triangles must be found with
        // identical, vertex-ordered index triples.
        let matches = candidate_matches(&a, &b, 1e-9);
        let exact = matches.iter().filter(|&&(i, j)| a[i].v == b[j].v).count();
        assert!(exact >= a.len() * 9 / 10, "{exact} of {}", a.len());
        for t in &a {
            assert!(t.inv[0] <= 1.0 && t.inv[1] <= 1.0 && t.inv[0] > 0.0 && t.inv[1] > 0.0);
        }
    }

    #[test]
    fn mirror_image_flips_orientation() {
        let pts = random_points(20, 5);
        let mirrored: Vec<_> = pts.iter().map(|p| (-p.0, p.1)).collect();
        let a = build(&pts, 4, 3.0);
        let b = build(&mirrored, 4, 3.0);
        assert!(candidate_matches(&a, &b, 1e-9).iter().all(|&(i, j)| a[i].v != b[j].v));
    }

    #[test]
    fn too_few_points() {
        assert!(build(&random_points(2, 1), 4, 1.0).is_empty());
        assert_eq!(build(&random_points(3, 1), 4, 1.0).len(), 1);
    }
}
