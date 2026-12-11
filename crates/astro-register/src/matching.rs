//! Star-list registration: triangle matching, RANSAC and iterative least-squares refinement.

use astro_core::geom::Transform;
use astro_stars::Star;
use serde::{Deserialize, Serialize};

use crate::fit::{fit_similarity, fit_transform};
use crate::grid::Grid;
use crate::triangles;

/// Geometric model fitted between frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransformModel {
    /// Six-parameter affine (shift, rotation, scale, shear). Right for frames from the same
    /// optical train.
    #[default]
    Affine,
    /// Second-order polynomial (12 parameters); absorbs mild differential distortion, e.g.
    /// between nights, across a meridian flip with a field flattener, or large dithers.
    Poly2,
}

/// Settings for [`register`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchOptions {
    /// Brightest stars of each list used to build triangles and score hypotheses.
    pub max_stars: usize,
    /// Transform model of the final fit.
    pub model: TransformModel,
    /// Radius (reference pixels) within which a transformed frame star matches a reference star.
    pub tolerance_px: f64,
    /// Minimum matched star pairs for a registration to be accepted.
    pub min_inliers: usize,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self { max_stars: 60, model: TransformModel::Affine, tolerance_px: 2.0, min_inliers: 8 }
    }
}

/// Result of [`register`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registration {
    /// Frame pixel → reference pixel.
    pub to_ref: Transform,
    /// Reference pixel → frame pixel (what [`resample`](crate::resample()) needs). The exact inverse for an
    /// affine fit; fitted separately by least squares on the same pairs for `Poly2`.
    pub from_ref: Transform,
    /// Number of matched star pairs used in the final fit.
    pub inliers: usize,
    /// RMS residual of the matched pairs under `to_ref`, in reference pixels.
    pub rms_px: f64,
    /// Matched pairs as `(reference star index, frame star index)` into the input slices,
    /// sorted by reference index.
    pub pairs: Vec<(usize, usize)>,
}

/// Why [`register`] failed.
#[derive(Debug, thiserror::Error)]
pub enum RegisterError {
    /// One of the lists has fewer than three usable (finite) stars; carries the smaller count.
    #[error("too few stars: {0}")]
    TooFewStars(usize),
    /// No transform reached `min_inliers` matched pairs; carries the best count found.
    #[error("no consistent match found ({0} inliers)")]
    NoMatch(usize),
}

/// Nearest neighbours joined to each star to form triangles: `C(5, 3) = 10` per star.
const NEIGHBOURS: usize = 4;
/// Maximum distance in `(L1/L0, L2/L1)` space between matched triangles.
const INVARIANT_EPS: f64 = 0.03;
/// Upper bound on RANSAC hypotheses (candidate triangle pairs, best invariant match first).
const MAX_HYPOTHESES: usize = 10_000;
/// Stop RANSAC once a hypothesis explains this fraction of the smaller bright-star list.
const EARLY_EXIT_FRACTION: f64 = 0.5;
/// Least-squares refinement rounds per model (stops early once the pair set is stable).
const REFINE_ROUNDS: usize = 3;
/// Pairs needed before a `Poly2` fit is attempted (twice its 6 parameters per axis).
const POLY2_MIN_INLIERS: usize = 12;

/// Register `frame` against `reference` from their star lists.
///
/// Algorithm:
/// 1. **Asterisms.** The brightest `max_stars` of each list form triangles with their four
///    nearest neighbours, described by similarity-invariant side ratios (Groth 1986, AJ 91, 1244;
///    Valdes et al. 1995, PASP 107, 1119; astroalign: Beroiz, Cabral & Sanchez 2020, Astronomy &
///    Computing 32, 100384). Triangles are matched in invariant space (same orientation only, so
///    mirror-imaged frames are not matched); sorting vertices by opposite side length pairs
///    their stars.
/// 2. **RANSAC** (Fischler & Bolles 1981, CACM 24, 381), deterministic: candidate triangle pairs
///    are tried in order of invariant distance. Each proposes a similarity transform; its score
///    is the number of bright frame stars landing within `tolerance_px` of any reference star
///    (grid-accelerated). The best hypothesis wins; the search stops early once half the bright
///    stars agree.
/// 3. **Refinement.** Pairs are re-collected as mutual nearest neighbours within `tolerance_px`
///    over *all* stars, an affine transform is fitted to them by least squares, and this repeats
///    until the pair set is stable (≤ 3 rounds). For [`TransformModel::Poly2`] the same loop
///    then runs with the polynomial model, starting from the affine solution, provided at
///    least 12 pairs exist (otherwise the affine result is returned).
///
/// Handles any rotation (including the 180° of a meridian flip), shifts up to the frame size
/// (as long as enough stars overlap) and moderate scale changes.
pub fn register(reference: &[Star], frame: &[Star], opts: &MatchOptions) -> Result<Registration, RegisterError> {
    let r = StarSet::new(reference);
    let f = StarSet::new(frame);
    let fewest = r.pts.len().min(f.pts.len());
    if fewest < 3 {
        return Err(RegisterError::TooFewStars(fewest));
    }
    let tol = if opts.tolerance_px.is_finite() && opts.tolerance_px > 0.0 { opts.tolerance_px } else { 2.0 };
    let bright = opts.max_stars.max(3);
    let r_bright = &r.pts[..bright.min(r.pts.len())];
    let f_bright = &f.pts[..bright.min(f.pts.len())];
    let ref_grid = Grid::new(&r.pts, tol);

    let ctx = Context { ref_pts: &r.pts, ref_grid: &ref_grid, frame_pts: &f.pts, tol };
    let early_exit = opts.min_inliers.max((EARLY_EXIT_FRACTION * r_bright.len().min(f_bright.len()) as f64) as usize);
    let Some(hypothesis) = best_hypothesis(r_bright, f_bright, &ctx, early_exit) else {
        return Err(RegisterError::NoMatch(0));
    };

    let (mut to_ref, mut pairs) = ctx.refine(hypothesis, TransformModel::Affine);
    if opts.model == TransformModel::Poly2 && pairs.len() >= POLY2_MIN_INLIERS {
        let (poly, poly_pairs) = ctx.refine(to_ref, TransformModel::Poly2);
        if matches!(poly, Transform::Poly2(_)) && poly_pairs.len() >= POLY2_MIN_INLIERS {
            (to_ref, pairs) = (poly, poly_pairs);
        }
    }

    let inliers = pairs.len();
    if inliers < opts.min_inliers.max(3) {
        return Err(RegisterError::NoMatch(inliers));
    }
    let from_ref = match to_ref {
        Transform::Affine(_) => to_ref.inverse(),
        Transform::Poly2(_) => {
            let (src, dst): (Vec<_>, Vec<_>) = pairs.iter().map(|&(ri, fi)| (r.pts[ri], f.pts[fi])).unzip();
            fit_transform(&src, &dst, TransformModel::Poly2)
        }
    }
    .ok_or(RegisterError::NoMatch(inliers))?;

    let sum2: f64 = pairs
        .iter()
        .map(|&(ri, fi)| {
            let (x, y) = to_ref.apply(f.pts[fi].0, f.pts[fi].1);
            (x - r.pts[ri].0).powi(2) + (y - r.pts[ri].1).powi(2)
        })
        .sum();
    let rms_px = (sum2 / inliers as f64).sqrt();
    let mut pairs: Vec<(usize, usize)> = pairs.iter().map(|&(ri, fi)| (r.index[ri], f.index[fi])).collect();
    pairs.sort_unstable();
    Ok(Registration { to_ref, from_ref, inliers, rms_px, pairs })
}

/// Finite star positions sorted by decreasing flux (ties by input order), with their input indices.
struct StarSet {
    pts: Vec<(f64, f64)>,
    index: Vec<usize>,
}

impl StarSet {
    fn new(stars: &[Star]) -> Self {
        let mut order: Vec<usize> =
            (0..stars.len()).filter(|&i| stars[i].x.is_finite() && stars[i].y.is_finite()).collect();
        let flux = |i: usize| if stars[i].flux.is_nan() { f64::NEG_INFINITY } else { stars[i].flux };
        order.sort_by(|&a, &b| flux(b).total_cmp(&flux(a)).then(a.cmp(&b)));
        Self { pts: order.iter().map(|&i| (stars[i].x, stars[i].y)).collect(), index: order }
    }
}

/// Shared state for scoring and refinement.
struct Context<'a> {
    ref_pts: &'a [(f64, f64)],
    ref_grid: &'a Grid<'a>,
    frame_pts: &'a [(f64, f64)],
    tol: f64,
}

/// Deterministic RANSAC over triangle correspondences; returns the best similarity hypothesis.
fn best_hypothesis(
    r_bright: &[(f64, f64)],
    f_bright: &[(f64, f64)],
    ctx: &Context<'_>,
    early_exit: usize,
) -> Option<Transform> {
    // Sides shorter than twice the match radius give noisy invariants and poorly constrained transforms.
    let min_side = 2.0 * ctx.tol;
    let rt = triangles::build(r_bright, NEIGHBOURS, min_side);
    let ft = triangles::build(f_bright, NEIGHBOURS, min_side);
    let candidates = triangles::candidate_matches(&rt, &ft, INVARIANT_EPS);
    let tol2 = ctx.tol * ctx.tol;
    // (inliers, Σd², transform): more inliers wins, then the tighter fit.
    let mut best: Option<(usize, f64, Transform)> = None;
    for &(ri, fi) in candidates.iter().take(MAX_HYPOTHESES) {
        let src = ft[fi].v.map(|i| f_bright[i]);
        let dst = rt[ri].v.map(|i| r_bright[i]);
        let Some(t) = fit_similarity(&src, &dst) else { continue };
        // A true match is (almost) exactly similar; distorted ones from ambiguous vertex
        // orderings or coincidental shapes are rejected before the costlier scoring.
        let consistent = src.iter().zip(&dst).all(|(s, d)| {
            let (x, y) = t.apply(s.0, s.1);
            (x - d.0).powi(2) + (y - d.1).powi(2) <= tol2
        });
        if !consistent {
            continue;
        }
        let (n, ss) = ctx.score(&t, f_bright);
        if best.as_ref().is_none_or(|b| n > b.0 || (n == b.0 && ss < b.1)) {
            best = Some((n, ss, t));
            if n >= early_exit {
                break;
            }
        }
    }
    best.map(|b| b.2)
}

impl Context<'_> {
    /// Number of `pts` that `t` maps within `tol` of a reference star, and their Σd².
    fn score(&self, t: &Transform, pts: &[(f64, f64)]) -> (usize, f64) {
        pts.iter().fold((0, 0.0), |(n, ss), p| {
            let (x, y) = t.apply(p.0, p.1);
            match self.ref_grid.nearest(x, y, self.tol) {
                Some((_, d2)) => (n + 1, ss + d2),
                None => (n, ss),
            }
        })
    }

    /// `(reference, frame)` index pairs that are mutual nearest neighbours within `tol` after
    /// mapping the frame stars through `t`, ordered by frame index.
    fn mutual_pairs(&self, t: &Transform) -> Vec<(usize, usize)> {
        let mapped: Vec<(f64, f64)> = self.frame_pts.iter().map(|p| t.apply(p.0, p.1)).collect();
        let mapped_grid = Grid::new(&mapped, self.tol);
        mapped
            .iter()
            .enumerate()
            .filter_map(|(fi, m)| {
                let (ri, _) = self.ref_grid.nearest(m.0, m.1, self.tol)?;
                let (back, _) = mapped_grid.nearest(self.ref_pts[ri].0, self.ref_pts[ri].1, self.tol)?;
                (back == fi).then_some((ri, fi))
            })
            .collect()
    }

    fn fit_pairs(&self, pairs: &[(usize, usize)], model: TransformModel) -> Option<Transform> {
        let (src, dst): (Vec<_>, Vec<_>) = pairs.iter().map(|&(ri, fi)| (self.frame_pts[fi], self.ref_pts[ri])).unzip();
        fit_transform(&src, &dst, model)
    }

    /// Iterative least squares from `start`: collect mutual pairs, fit `model`, re-collect, until
    /// the pair set stops changing or [`REFINE_ROUNDS`] fits were made. The returned transform is
    /// always the least-squares fit to the returned pairs (or `start` if no fit was possible).
    fn refine(&self, start: Transform, model: TransformModel) -> (Transform, Vec<(usize, usize)>) {
        let min_pairs = match model {
            TransformModel::Affine => 3,
            TransformModel::Poly2 => POLY2_MIN_INLIERS,
        };
        let mut pairs = self.mutual_pairs(&start);
        let mut t = start;
        let mut fitted = false;
        for _ in 0..REFINE_ROUNDS {
            let Some(next) = self.fit_pairs(&pairs, model) else { break };
            t = next;
            fitted = true;
            let next_pairs = self.mutual_pairs(&t);
            if next_pairs == pairs || next_pairs.len() < min_pairs {
                break;
            }
            pairs = next_pairs;
            fitted = false;
        }
        if !fitted && let Some(next) = self.fit_pairs(&pairs, model) {
            t = next;
        }
        (t, pairs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    const W: f64 = 2000.0;
    const H: f64 = 1500.0;

    fn star(x: f64, y: f64, flux: f64) -> Star {
        Star { x, y, flux, peak: 0.0, fwhm: 3.0, hfr: 1.5, eccentricity: 0.0, theta: 0.0, snr: 100.0, saturated: false }
    }

    /// Power-law flux (dN/dF ∝ F⁻²) between 1 and 1000.
    fn flux(rng: &mut Rng) -> f64 {
        1.0 / (1.0 - rng.uniform() * 0.999)
    }

    fn inside(p: (f64, f64)) -> bool {
        p.0 >= 0.0 && p.0 < W && p.1 >= 0.0 && p.1 < H
    }

    /// Ground-truth star field seen by a reference and a frame related by `truth` (frame →
    /// reference). Each list gets σ = `jitter` px of position noise, loses 10% of its stars and
    /// gains 10% spurious ones; fluxes carry 5% noise. Returns (reference, frame).
    fn scenario(truth: &Transform, n: usize, jitter: f64, seed: u64) -> (Vec<Star>, Vec<Star>) {
        let mut rng = Rng::new(seed);
        let mut reference = Vec::new();
        let mut frame = Vec::new();
        for _ in 0..n {
            // Uniform in a region around the frame large enough to cover the reference too.
            let p = (rng.range(-0.5 * W, 1.5 * W), rng.range(-0.5 * H, 1.5 * H));
            let q = truth.apply(p.0, p.1);
            let f = flux(&mut rng);
            if inside(p) && rng.uniform() >= 0.1 {
                let g = (rng.gaussian(), rng.gaussian(), rng.gaussian());
                frame.push(star(p.0 + jitter * g.0, p.1 + jitter * g.1, f * (1.0 + 0.05 * g.2)));
            }
            if inside(q) && rng.uniform() >= 0.1 {
                let g = (rng.gaussian(), rng.gaussian(), rng.gaussian());
                reference.push(star(q.0 + jitter * g.0, q.1 + jitter * g.1, f * (1.0 + 0.05 * g.2)));
            }
        }
        for list in [&mut reference, &mut frame] {
            let spurious = list.len() / 10;
            for _ in 0..spurious {
                let s = star(rng.range(0.0, W), rng.range(0.0, H), flux(&mut rng));
                list.push(s);
            }
            // Mix spurious stars in so they are not all at the end.
            for i in (1..list.len()).rev() {
                let j = (rng.uniform() * (i + 1) as f64) as usize;
                list.swap(i, j.min(i));
            }
        }
        (reference, frame)
    }

    /// Rotation by `deg` about the frame centre, then scale and shift.
    fn centred_similarity(scale: f64, deg: f64, dx: f64, dy: f64) -> Transform {
        let (cx, cy) = (W / 2.0, H / 2.0);
        let rot = Transform::similarity(scale, deg.to_radians(), 0.0, 0.0);
        let back = Transform::translation(cx + dx, cy + dy);
        back.after(&rot).unwrap().after(&Transform::translation(-cx, -cy)).unwrap()
    }

    /// Max |estimate − truth| over a grid of frame points that land inside the reference.
    fn max_error(est: &Transform, truth: &Transform) -> f64 {
        let mut worst: f64 = 0.0;
        for i in 0..=20 {
            for j in 0..=20 {
                let p = (W * i as f64 / 20.0, H * j as f64 / 20.0);
                let q = truth.apply(p.0, p.1);
                if !inside(q) {
                    continue;
                }
                let e = est.apply(p.0, p.1);
                worst = worst.max((e.0 - q.0).hypot(e.1 - q.1));
            }
        }
        worst
    }

    #[test]
    fn recovers_similarity_transforms() {
        let cases = [
            (1.0, 0.5, 200.0, -150.0),
            (1.01, 30.0, -200.0, 120.0),
            (1.0, 180.0, 150.0, 200.0),
            (0.99, -179.7, -200.0, -200.0),
            (1.01, 90.0, 0.0, 0.0),
        ];
        for (k, &(scale, deg, dx, dy)) in cases.iter().enumerate() {
            let truth = centred_similarity(scale, deg, dx, dy);
            let (reference, frame) = scenario(&truth, 700, 0.05, 100 + k as u64);
            let reg = register(&reference, &frame, &MatchOptions::default())
                .unwrap_or_else(|e| panic!("case {k} ({deg}°): {e}"));
            let err = max_error(&reg.to_ref, &truth);
            assert!(err < 0.05, "case {k}: max error {err} px, {} inliers", reg.inliers);
            assert!(reg.rms_px < 0.15, "case {k}: rms {}", reg.rms_px);
            assert!(reg.inliers > 50, "case {k}: {} inliers", reg.inliers);
            // Every reported pair is a true correspondence.
            for &(ri, fi) in &reg.pairs {
                let q = truth.apply(frame[fi].x, frame[fi].y);
                assert!((q.0 - reference[ri].x).hypot(q.1 - reference[ri].y) < 0.5, "case {k}: bad pair");
            }
            // from_ref inverts to_ref.
            let (x, y) = reg.from_ref.apply(700.0, 300.0);
            let back = reg.to_ref.apply(x, y);
            assert!((back.0 - 700.0).abs() < 1e-9 && (back.1 - 300.0).abs() < 1e-9);
        }
    }

    #[test]
    fn large_dither_with_partial_overlap() {
        // Only about a third of the field overlaps, so fewer pairs constrain the fit.
        let truth = centred_similarity(1.0, 3.0, 1100.0, 400.0);
        let (reference, frame) = scenario(&truth, 700, 0.05, 21);
        let reg = register(&reference, &frame, &MatchOptions::default()).unwrap();
        assert!(reg.inliers > 30, "{} inliers", reg.inliers);
        let err = max_error(&reg.to_ref, &truth);
        assert!(err < 0.15, "max error {err} px");
    }

    #[test]
    fn poly2_recovers_quadratic_distortion() {
        // Affine part plus a quadratic term worth ≈ 4 px at the corners.
        let k = 4.0 / (1000.0 * 1000.0);
        let (cx, cy) = (W / 2.0, H / 2.0);
        let a = centred_similarity(1.0, 1.5, 40.0, -25.0);
        let Transform::Affine(c) = a else { unreachable!() };
        // x' = A(x) + k·(x − cx)² , y' = A(y) + k·(x − cx)(y − cy), expanded into monomials.
        let truth = Transform::Poly2([
            c[0] + k * cx * cx,
            c[1] - 2.0 * k * cx,
            c[2],
            k,
            0.0,
            0.0,
            c[3] + k * cx * cy,
            c[4] - k * cy,
            c[5] - k * cx,
            0.0,
            k,
            0.0,
        ]);
        let (reference, frame) = scenario(&truth, 700, 0.05, 7);
        let opts = MatchOptions { model: TransformModel::Poly2, ..Default::default() };
        let reg = register(&reference, &frame, &opts).unwrap();
        assert!(matches!(reg.to_ref, Transform::Poly2(_)));
        assert!(matches!(reg.from_ref, Transform::Poly2(_)));
        let err = max_error(&reg.to_ref, &truth);
        assert!(err < 0.05, "max error {err} px");
        assert!(reg.rms_px < 0.15, "rms {}", reg.rms_px);
        // from_ref ∘ to_ref ≈ identity over the overlap.
        for p in [(500.0, 400.0), (1500.0, 1100.0), (1000.0, 750.0)] {
            let q = reg.to_ref.apply(p.0, p.1);
            let b = reg.from_ref.apply(q.0, q.1);
            assert!((b.0 - p.0).hypot(b.1 - p.1) < 0.05, "{p:?} -> {b:?}");
        }
        // An affine fit cannot follow the distortion.
        let affine = register(&reference, &frame, &MatchOptions::default()).unwrap();
        assert!(max_error(&affine.to_ref, &truth) > 0.5);
    }

    #[test]
    fn poly2_falls_back_to_affine_with_few_pairs() {
        let truth = Transform::translation(3.0, 4.0);
        let (reference, frame) = scenario(&truth, 30, 0.05, 11);
        let opts = MatchOptions { model: TransformModel::Poly2, min_inliers: 5, ..Default::default() };
        let reg = register(&reference, &frame, &opts).unwrap();
        assert!(reg.inliers < POLY2_MIN_INLIERS, "{} inliers", reg.inliers);
        assert!(matches!(reg.to_ref, Transform::Affine(_)));
    }

    #[test]
    fn unrelated_fields_fail() {
        for seed in 0..4 {
            let (reference, _) = scenario(&Transform::IDENTITY, 600, 0.05, 1000 + seed);
            let (_, frame) = scenario(&Transform::IDENTITY, 600, 0.05, 2000 + seed);
            match register(&reference, &frame, &MatchOptions::default()) {
                Err(RegisterError::NoMatch(n)) => assert!(n < 8),
                other => panic!("seed {seed}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn too_few_stars() {
        let a = vec![star(1.0, 2.0, 5.0), star(10.0, 20.0, 4.0), star(30.0, 5.0, 3.0)];
        let b = vec![star(1.0, 2.0, 5.0), star(f64::NAN, 1.0, 9.0), star(10.0, 20.0, 4.0)];
        assert!(matches!(register(&a, &b, &MatchOptions::default()), Err(RegisterError::TooFewStars(2))));
        assert!(matches!(register(&[], &a, &MatchOptions::default()), Err(RegisterError::TooFewStars(0))));
        // Three stars are enough to try, but cannot reach the default 8 inliers.
        assert!(matches!(register(&a, &a, &MatchOptions::default()), Err(RegisterError::NoMatch(_))));
    }

    #[test]
    fn deterministic() {
        let truth = centred_similarity(1.0, 12.0, 30.0, 10.0);
        let (reference, frame) = scenario(&truth, 700, 0.1, 3);
        let a = register(&reference, &frame, &MatchOptions::default()).unwrap();
        let b = register(&reference, &frame, &MatchOptions::default()).unwrap();
        assert_eq!(a.to_ref, b.to_ref);
        assert_eq!(a.pairs, b.pairs);
    }

    #[test]
    fn options_serde() {
        let o: MatchOptions = serde_json::from_str(r#"{"model":"poly2"}"#).unwrap();
        assert_eq!(o.model, TransformModel::Poly2);
        assert_eq!((o.max_stars, o.min_inliers, o.tolerance_px), (60, 8, 2.0));
        let r = Registration {
            to_ref: Transform::IDENTITY,
            from_ref: Transform::IDENTITY,
            inliers: 9,
            rms_px: 0.1,
            pairs: vec![(0, 1)],
        };
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains(r#""inliers":9"#), "{s}");
    }
}
