//! Alignment: global (whole disc or surface) and multi-point (local shifts at alignment points).
//!
//! **Shift convention.** A shift `s` maps reference coordinates to frame coordinates:
//! `frame(p + s) ≈ reference(p)`. Warping a frame onto the reference samples it at `p + s(p)`.
//!
//! **Global.** Planets drift by tens or hundreds of pixels between frames, more than a
//! correlation window tolerates, so the intensity-weighted centroid of the disc gives a coarse
//! integer offset first; phase correlation (Kuglin & Hines 1975) of Hann-windowed patches
//! around the disc then gives the sub-pixel shift. For a surface that fills the frame (Moon,
//! Sun) the centroid is meaningless and phase correlation runs on a central window (on 2×2
//! binned data for large frames). The cross-power spectrum is normalized by `|X|^0.75` rather
//! than `|X|` ("generalized" phase correlation), which keeps the peak sharp but smooth enough
//! for a parabolic sub-pixel fit and is less noise-sensitive than pure phase correlation.
//!
//! **Multi-point (MAP).** Atmospheric seeing is not a rigid shift: the isoplanatic patch is a
//! few arc-seconds, so different parts of the disc move differently in each frame. As in
//! AutoStakkert! and PlanetarySystemStacker, a grid of alignment points (APs) is placed on the
//! reference where there is signal and structure; each AP's shift in each frame comes from the
//! correlation of a small patch, bad matches (weak peak, too large) are dropped, and the dense
//! shift field is the Gaussian-weighted average of the valid AP shifts (falling back to the
//! global shift far from any AP).

use serde::{Deserialize, Serialize};

use crate::fft::{C32, Fft2};
use crate::frame::{Plane, centroid, gaussian_blur, object_threshold};

/// A shift with its correlation peak strength (peak-to-sidelobe ratio).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShiftEstimate {
    pub dx: f32,
    pub dy: f32,
    pub psr: f32,
}

/// FFT correlation of square power-of-two windows.
#[derive(Clone, Debug)]
pub struct Correlator {
    fft: Fft2,
    hann: Vec<f32>,
    lowpass: Vec<f32>,
}

impl Correlator {
    pub fn new(n: usize) -> Self {
        let w: Vec<f32> = (0..n)
            .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * (i as f64 + 0.5) / n as f64).cos()) as f32)
            .collect();
        let hann = (0..n * n).map(|i| w[i % n] * w[i / n]).collect();
        // Gaussian low-pass on the cross-power spectrum (σ = 0.2·n frequency bins, i.e. 40 % of
        // Nyquist): frequencies beyond the seeing cut-off hold only noise, which the
        // normalization would otherwise amplify. It also smooths the correlation peak.
        let sk = 0.2 * n as f32;
        let freq = |i: usize| if i <= n / 2 { i as f32 } else { i as f32 - n as f32 };
        let lowpass = (0..n * n)
            .map(|i| {
                let (u, v) = (freq(i % n), freq(i / n));
                (-(u * u + v * v) / (2.0 * sk * sk)).exp()
            })
            .collect();
        Self { fft: Fft2::new(n), hann, lowpass }
    }

    pub fn size(&self) -> usize {
        self.fft.size()
    }

    /// Spectrum of the mean-subtracted, Hann-windowed `n × n` patch whose top-left pixel is
    /// `(x0, y0)` (clamped at the borders).
    pub fn spectrum(&self, p: &Plane, x0: isize, y0: isize) -> Vec<C32> {
        let n = self.size();
        let mut v: Vec<f32> = Vec::with_capacity(n * n);
        for y in 0..n as isize {
            for x in 0..n as isize {
                v.push(p.at_clamped(x0 + x, y0 + y));
            }
        }
        self.windowed_spectrum(v)
    }

    /// Like [`Self::spectrum`] for a fractional origin (bicubic resampling).
    pub fn spectrum_at(&self, p: &Plane, x0: f32, y0: f32) -> Vec<C32> {
        let n = self.size();
        let mut v: Vec<f32> = Vec::with_capacity(n * n);
        for y in 0..n {
            for x in 0..n {
                let (sx, sy) = (x0 + x as f32, y0 + y as f32);
                v.push(p.sample_bicubic(sx, sy).unwrap_or_else(|| p.sample_bilinear(sx, sy)));
            }
        }
        self.windowed_spectrum(v)
    }

    fn windowed_spectrum(&self, v: Vec<f32>) -> Vec<C32> {
        let mean = v.iter().sum::<f32>() / v.len() as f32;
        let mut c: Vec<C32> = v.iter().zip(&self.hann).map(|(a, w)| C32::new((a - mean) * w, 0.0)).collect();
        self.fft.transform(&mut c, false);
        c
    }

    /// Shift `d` with `frame(x + d) ≈ reference(x)` between two spectra, searched within
    /// `max_shift` pixels. The sub-pixel position comes from a least-squares 2-D quadratic
    /// fitted to the 3×3 neighbourhood of the peak (handles ridges that are not axis-aligned,
    /// e.g. at a planet's limb).
    pub fn correlate(&self, reference: &[C32], frame: &[C32], max_shift: f32) -> Option<ShiftEstimate> {
        let n = self.size();
        let mut x: Vec<C32> = reference
            .iter()
            .zip(frame)
            .zip(&self.lowpass)
            .map(|((r, f), lp)| {
                let c = r.conj().cmul(*f);
                let m = (c.norm().powf(0.75) + 1e-12) / lp;
                C32::new(c.re / m, c.im / m)
            })
            .collect();
        self.fft.transform(&mut x, true);
        let s: Vec<f32> = x.iter().map(|c| c.re).collect();
        let r = max_shift.min(n as f32 / 2.0 - 1.0).max(1.0) as isize;
        let at = |dx: isize, dy: isize| s[dy.rem_euclid(n as isize) as usize * n + dx.rem_euclid(n as isize) as usize];
        let mut best = (0isize, 0isize, f32::NEG_INFINITY);
        for dy in -r..=r {
            for dx in -r..=r {
                let v = at(dx, dy);
                if v > best.2 {
                    best = (dx, dy, v);
                }
            }
        }
        if !best.2.is_finite() {
            return None;
        }
        let (bx, by, peak) = best;
        let f = |i: isize, j: isize| f64::from(at(bx + i, by + j));
        let (fx, fy) = quadratic_peak(&f);
        let mean = s.iter().sum::<f32>() / s.len() as f32;
        let var = s.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / s.len() as f32;
        let psr = (peak - mean) / var.sqrt().max(1e-20);
        Some(ShiftEstimate { dx: bx as f32 + fx, dy: by as f32 + fy, psr })
    }

    /// Shift of the patch of `frame` at `(x0, y0)` against `reference`, refined by resampling
    /// the patch at the estimate and correlating again (the residual is then small, where the
    /// peak fit is least biased).
    pub fn track(&self, reference: &[C32], frame: &Plane, x0: f32, y0: f32, max_shift: f32) -> Option<ShiftEstimate> {
        let first = self.correlate(reference, &self.spectrum_at(frame, x0, y0), max_shift)?;
        let (mut dx, mut dy) = (first.dx, first.dy);
        for _ in 0..6 {
            let Some(e) = self.correlate(reference, &self.spectrum_at(frame, x0 + dx, y0 + dy), 1.0) else { break };
            dx += e.dx;
            dy += e.dy;
            if e.dx.hypot(e.dy) < 0.01 {
                break;
            }
        }
        Some(ShiftEstimate { dx, dy, psr: first.psr })
    }
}

/// Offset of the maximum of the quadratic fitted to `f(i, j)`, `i, j ∈ {−1, 0, 1}`; falls back
/// to separate 1-D parabolas when the fit has no maximum or lands outside the 3×3 cell.
fn quadratic_peak(f: &dyn Fn(isize, isize) -> f64) -> (f32, f32) {
    let (mut b, mut c, mut d, mut e, mut g) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for j in -1..=1isize {
        for i in -1..=1isize {
            let v = f(i, j);
            b += i as f64 * v / 6.0;
            c += j as f64 * v / 6.0;
            d += (if i == 0 { -2.0 } else { 1.0 }) * v / 6.0; // ½·∂²/∂x² averaged → x² coefficient
            g += (if j == 0 { -2.0 } else { 1.0 }) * v / 6.0;
            e += (i * j) as f64 * v / 4.0;
        }
    }
    // f ≈ a + b·x + c·y + d·x² + e·x·y + g·y²; gradient zero: [2d e; e 2g]·[x y] = −[b c].
    let det = 4.0 * d * g - e * e;
    if d < 0.0 && det > 1e-20 {
        let x = (-2.0 * g * b + e * c) / det;
        let y = (-2.0 * d * c + e * b) / det;
        if x.abs() <= 1.0 && y.abs() <= 1.0 {
            return (x as f32, y as f32);
        }
    }
    let parabola = |m: f64, c0: f64, p: f64| {
        let den = m - 2.0 * c0 + p;
        if den.abs() < 1e-20 { 0.0 } else { (0.5 * (m - p) / den).clamp(-0.5, 0.5) as f32 }
    };
    (parabola(f(-1, 0), f(0, 0), f(1, 0)), parabola(f(0, -1), f(0, 0), f(0, 1)))
}

/// Whether the target is a disc on a dark sky or a surface filling the frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneMode {
    /// Decide from the reference frame: surface when most of it is bright.
    #[default]
    Auto,
    Planet,
    Surface,
}

/// Fraction of pixels above the object threshold.
pub fn bright_fraction(p: &Plane) -> f64 {
    let b = gaussian_blur(p, 1.0);
    let (bg, t) = object_threshold(&b, 0.15);
    if t - bg < 1e-6 {
        return 1.0;
    }
    b.data.iter().filter(|&&v| v > t).count() as f64 / b.data.len().max(1) as f64
}

/// Resolve `Auto`.
pub fn resolve_mode(mode: SceneMode, reference: &Plane) -> SceneMode {
    match mode {
        SceneMode::Auto if bright_fraction(reference) > 0.45 => SceneMode::Surface,
        SceneMode::Auto => SceneMode::Planet,
        m => m,
    }
}

fn largest_pow2_le(v: usize) -> usize {
    if v < 2 { 1 } else { 1 << (usize::BITS - 1 - v.leading_zeros()) }
}

/// Measures the global shift of frames relative to a reference frame.
#[derive(Clone, Debug)]
pub struct GlobalAligner {
    corr: Correlator,
    reference: Vec<C32>,
    mode: SceneMode,
    /// Binning factor (1 or 2).
    bin: usize,
    /// Window centre in (binned) reference coordinates.
    centre: (f64, f64),
    ref_centroid: Option<(f64, f64)>,
}

impl GlobalAligner {
    /// `mode` must be resolved (not `Auto`).
    pub fn new(reference: &Plane, mode: SceneMode) -> Self {
        let min_dim = reference.width.min(reference.height);
        let bin = if mode == SceneMode::Surface && min_dim >= 1024 { 2 } else { 1 };
        let p = if bin == 2 { reference.bin2() } else { reference.clone() };
        let max_n = largest_pow2_le(p.width.min(p.height)).clamp(16, 512);
        let (centre, ref_centroid, n) = match mode {
            SceneMode::Planet => {
                let b = gaussian_blur(&p, 1.0);
                let (_, t) = object_threshold(&b, 0.15);
                let area = b.data.iter().filter(|&&v| v > t).count() as f64;
                let diameter = 2.0 * (area / std::f64::consts::PI).sqrt();
                let c = centroid(&b, t).unwrap_or((p.width as f64 / 2.0, p.height as f64 / 2.0));
                let n = ((diameter * 1.4) as usize).next_power_of_two().clamp(32, max_n.max(16));
                (c, Some(c), n.min(max_n))
            }
            _ => ((p.width as f64 / 2.0, p.height as f64 / 2.0), None, max_n),
        };
        let corr = Correlator::new(n);
        let (x0, y0) = Self::origin(centre, n);
        let reference = corr.spectrum(&p, x0, y0);
        Self { corr, reference, mode, bin, centre, ref_centroid }
    }

    fn origin(c: (f64, f64), n: usize) -> (isize, isize) {
        (c.0.round() as isize - n as isize / 2, c.1.round() as isize - n as isize / 2)
    }

    pub fn window(&self) -> usize {
        self.corr.size() * self.bin
    }

    /// Shift of `frame` (luminance, same size as the reference); `None` when no disc is found
    /// or the correlation fails.
    pub fn shift(&self, frame: &Plane) -> Option<ShiftEstimate> {
        let p = if self.bin == 2 { frame.bin2() } else { frame.clone() };
        let coarse = match (self.mode, self.ref_centroid) {
            (SceneMode::Planet, Some(rc)) => {
                let b = gaussian_blur(&p, 1.0);
                let (_, t) = object_threshold(&b, 0.15);
                let c = centroid(&b, t)?;
                ((c.0 - rc.0).round(), (c.1 - rc.1).round())
            }
            _ => (0.0, 0.0),
        };
        let n = self.corr.size();
        let (x0, y0) = Self::origin(self.centre, n);
        let (fx0, fy0) = ((x0 as f64 + coarse.0) as f32, (y0 as f64 + coarse.1) as f32);
        let e = self.corr.track(&self.reference, &p, fx0, fy0, n as f32 / 2.0 - 2.0)?;
        let b = self.bin as f32;
        Some(ShiftEstimate { dx: (e.dx + coarse.0 as f32) * b, dy: (e.dy + coarse.1 as f32) * b, psr: e.psr })
    }
}

/// An alignment point in reference coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AlignmentPoint {
    pub x: f32,
    pub y: f32,
}

/// AP placement settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApOptions {
    /// Patch size in pixels (rounded up to a power of two for the correlation); 0 disables MAP.
    pub size: usize,
    /// Largest local shift beyond the global one (pixels); `size / 4` when 0.
    pub search: usize,
    /// Minimum fraction of the patch on the object (above the signal threshold).
    pub min_coverage: f32,
    /// Minimum structure (smaller eigenvalue of the structure tensor, so a patch must have
    /// detail in every direction — a bare limb only constrains the shift across it), relative
    /// to the median of the candidate APs.
    pub min_contrast: f32,
    /// Minimum correlation peak-to-sidelobe ratio to trust an AP shift in a frame.
    pub min_psr: f32,
    /// Drop an AP shift that differs from the median of its neighbours by more than this
    /// (pixels); 0 disables the check.
    pub max_deviation: f32,
}

impl Default for ApOptions {
    fn default() -> Self {
        Self { size: 64, search: 0, min_coverage: 0.75, min_contrast: 0.4, min_psr: 6.0, max_deviation: 2.0 }
    }
}

impl ApOptions {
    pub fn search_radius(&self) -> f32 {
        if self.search > 0 { self.search as f32 } else { (self.size / 4).max(2) as f32 }
    }
}

/// Grid of APs (step `size / 2`) on the reference where there is signal and structure.
pub fn place_aps(reference: &Plane, o: &ApOptions) -> Vec<AlignmentPoint> {
    let size = o.size;
    if size < 8 || reference.width < size || reference.height < size {
        return Vec::new();
    }
    let b = gaussian_blur(reference, 1.0);
    let (_, t) = object_threshold(&b, 0.15);
    let step = (size / 2).max(4);
    let half = size / 2;
    let mut cands = Vec::new();
    let mut y = half;
    while y + half <= reference.height {
        let mut x = half;
        while x + half <= reference.width {
            let mut on = 0usize;
            for yy in y - half..y + half {
                for xx in x - half..x + half {
                    if b.at(xx, yy) > t {
                        on += 1;
                    }
                }
            }
            if on as f32 >= o.min_coverage * (size * size) as f32 {
                let q = min_structure(&b, x, y, half);
                cands.push((x as f32, y as f32, q));
            }
            x += step;
        }
        y += step;
    }
    if cands.is_empty() {
        return Vec::new();
    }
    let mut qs: Vec<f64> = cands.iter().map(|c| c.2).collect();
    qs.sort_by(f64::total_cmp);
    let median = qs[qs.len() / 2];
    cands
        .into_iter()
        .filter(|c| c.2 >= f64::from(o.min_contrast) * median)
        .map(|(x, y, _)| AlignmentPoint { x, y })
        .collect()
}

/// Smaller eigenvalue of the structure tensor `Σ ∇I ∇Iᵀ` over the patch (Shi & Tomasi 1994).
fn min_structure(b: &Plane, cx: usize, cy: usize, half: usize) -> f64 {
    let (mut xx, mut xy, mut yy) = (0f64, 0f64, 0f64);
    for y in cy - half..cy + half {
        for x in cx - half..cx + half {
            let (xi, yi) = (x as isize, y as isize);
            let gx = f64::from(b.at_clamped(xi + 1, yi) - b.at_clamped(xi - 1, yi));
            let gy = f64::from(b.at_clamped(xi, yi + 1) - b.at_clamped(xi, yi - 1));
            xx += gx * gx;
            xy += gx * gy;
            yy += gy * gy;
        }
    }
    let tr = xx + yy;
    let disc = ((xx - yy).powi(2) + 4.0 * xy * xy).sqrt();
    0.5 * (tr - disc)
}

/// Measures AP shifts against the reference.
#[derive(Clone, Debug)]
pub struct MultiPointAligner {
    corr: Correlator,
    pub aps: Vec<AlignmentPoint>,
    spectra: Vec<Vec<C32>>,
    search: f32,
    min_psr: f32,
    max_deviation: f32,
    /// Neighbours of each AP (within 1.6 AP sizes).
    neighbours: Vec<Vec<usize>>,
}

impl MultiPointAligner {
    pub fn new(reference: &Plane, aps: Vec<AlignmentPoint>, o: &ApOptions) -> Self {
        let n = o.size.next_power_of_two().max(16);
        let corr = Correlator::new(n);
        let spectra = aps
            .iter()
            .map(|a| corr.spectrum(reference, a.x as isize - n as isize / 2, a.y as isize - n as isize / 2))
            .collect();
        let reach = 1.6 * o.size as f32;
        let neighbours = aps
            .iter()
            .enumerate()
            .map(|(i, a)| {
                (0..aps.len()).filter(|&j| j != i && (aps[j].x - a.x).hypot(aps[j].y - a.y) <= reach).collect()
            })
            .collect();
        Self {
            corr,
            aps,
            spectra,
            search: o.search_radius(),
            min_psr: o.min_psr,
            max_deviation: o.max_deviation,
            neighbours,
        }
    }

    /// Local shift of each AP relative to the global shift `(gx, gy)`; `None` for APs whose
    /// match is not trustworthy in this frame.
    pub fn measure(&self, frame: &Plane, gx: f32, gy: f32) -> Vec<Option<(f32, f32)>> {
        let n = self.corr.size() as isize;
        let (ix, iy) = (gx.round(), gy.round());
        let raw: Vec<Option<(f32, f32)>> = self
            .aps
            .iter()
            .zip(&self.spectra)
            .map(|(a, rs)| {
                let x0 = (a.x as isize - n / 2) as f32 + ix;
                let y0 = (a.y as isize - n / 2) as f32 + iy;
                let e = self.corr.track(rs, frame, x0, y0, self.search + 1.0)?;
                let (dx, dy) = (e.dx + ix - gx, e.dy + iy - gy);
                (e.psr >= self.min_psr && dx.hypot(dy) <= self.search).then_some((dx, dy))
            })
            .collect();
        self.reject_outliers(raw)
    }

    /// Drop shifts that disagree with the median of at least three valid neighbours.
    fn reject_outliers(&self, raw: Vec<Option<(f32, f32)>>) -> Vec<Option<(f32, f32)>> {
        if self.max_deviation <= 0.0 {
            return raw;
        }
        let median = |mut v: Vec<f32>| {
            v.sort_by(f32::total_cmp);
            let m = v.len() / 2;
            if v.len().is_multiple_of(2) { 0.5 * (v[m - 1] + v[m]) } else { v[m] }
        };
        raw.iter()
            .enumerate()
            .map(|(i, s)| {
                let (dx, dy) = (*s)?;
                let nb: Vec<(f32, f32)> = self.neighbours[i].iter().filter_map(|&j| raw[j]).collect();
                if nb.len() < 3 {
                    return Some((dx, dy));
                }
                let mx = median(nb.iter().map(|v| v.0).collect());
                let my = median(nb.iter().map(|v| v.1).collect());
                ((dx - mx).hypot(dy - my) <= self.max_deviation).then_some((dx, dy))
            })
            .collect()
    }
}

/// A dense field sampled on a coarse grid: local shift (`dx`, `dy`) and a weight per cell.
#[derive(Clone, Debug)]
pub struct ShiftField {
    pub cell: usize,
    pub gw: usize,
    pub gh: usize,
    pub dx: Vec<f32>,
    pub dy: Vec<f32>,
    pub weight: Vec<f32>,
    pub gx: f32,
    pub gy: f32,
}

impl ShiftField {
    /// Global shift only.
    pub fn rigid(gx: f32, gy: f32) -> Self {
        Self { cell: usize::MAX, gw: 0, gh: 0, dx: Vec::new(), dy: Vec::new(), weight: Vec::new(), gx, gy }
    }

    /// Interpolate AP shifts and AP weights (`ap_weights[i] ∈ [0, 1]`, 1 when absent) on the
    /// AP lattice (nodes every `step` pixels; [`place_aps`] puts APs on multiples of `step`).
    /// A node holding a valid AP takes its shift; other nodes (invalid APs, and nodes off the
    /// object) take a Gaussian-weighted average (σ = `step`) of valid APs nearby, fading to the
    /// global shift (and weight 1) far from any. Pixels interpolate the nodes bilinearly.
    pub fn interpolate(
        width: usize,
        height: usize,
        aps: &[AlignmentPoint],
        shifts: &[Option<(f32, f32)>],
        ap_weights: Option<&[f32]>,
        step: usize,
        gx: f32,
        gy: f32,
    ) -> Self {
        let cell = step.max(2);
        let (gw, gh) = (width.div_ceil(cell) + 1, height.div_ceil(cell) + 1);
        let (mut dx, mut dy, mut weight) = (vec![0f32; gw * gh], vec![0f32; gw * gh], vec![1f32; gw * gh]);
        let mut at_node: std::collections::HashMap<(usize, usize), usize> = std::collections::HashMap::new();
        for (k, a) in aps.iter().enumerate() {
            let (i, j) = ((a.x / cell as f32).round(), (a.y / cell as f32).round());
            if i >= 0.0 && j >= 0.0 && ((i * cell as f32) - a.x).abs() < 0.5 && ((j * cell as f32) - a.y).abs() < 0.5 {
                at_node.insert((i as usize, j as usize), k);
            }
        }
        let sigma = cell as f32;
        let inv = 1.0 / (2.0 * sigma * sigma);
        let cutoff = (3.0 * sigma).powi(2);
        const PRIOR: f32 = 0.05;
        for j in 0..gh {
            for i in 0..gw {
                let c = j * gw + i;
                let own = at_node.get(&(i, j)).copied();
                if let Some(k) = own
                    && let Some(Some((x, y))) = shifts.get(k)
                {
                    dx[c] = *x;
                    dy[c] = *y;
                    weight[c] = ap_weights.map_or(1.0, |v| v[k]);
                    continue;
                }
                let (px, py) = ((i * cell) as f32, (j * cell) as f32);
                let (mut sw, mut sx, mut sy, mut sws, mut swa) = (0f32, 0f32, 0f32, 0f32, 0f32);
                for (k, a) in aps.iter().enumerate() {
                    let d2 = (a.x - px).powi(2) + (a.y - py).powi(2);
                    if d2 > cutoff {
                        continue;
                    }
                    let w = (-d2 * inv).exp();
                    swa += w;
                    sws += w * ap_weights.map_or(1.0, |v| v[k]);
                    if let Some(Some((x, y))) = shifts.get(k) {
                        sw += w;
                        sx += w * x;
                        sy += w * y;
                    }
                }
                dx[c] = sx / (sw + PRIOR);
                dy[c] = sy / (sw + PRIOR);
                weight[c] = match own {
                    Some(k) => ap_weights.map_or(1.0, |v| v[k]),
                    None => (sws + PRIOR) / (swa + PRIOR),
                };
            }
        }
        Self { cell, gw, gh, dx, dy, weight, gx, gy }
    }

    /// Total shift and weight at reference pixel `(x, y)`.
    #[inline]
    pub fn at(&self, x: usize, y: usize) -> (f32, f32, f32) {
        if self.gw == 0 {
            return (self.gx, self.gy, 1.0);
        }
        let fx = x as f32 / self.cell as f32;
        let fy = y as f32 / self.cell as f32;
        let (i0, j0) = ((fx as usize).min(self.gw - 2), (fy as usize).min(self.gh - 2));
        let (tx, ty) = (fx - i0 as f32, fy - j0 as f32);
        let lerp = |v: &[f32]| {
            let a = v[j0 * self.gw + i0] * (1.0 - tx) + v[j0 * self.gw + i0 + 1] * tx;
            let b = v[(j0 + 1) * self.gw + i0] * (1.0 - tx) + v[(j0 + 1) * self.gw + i0 + 1] * tx;
            a * (1.0 - ty) + b * ty
        };
        (self.gx + lerp(&self.dx), self.gy + lerp(&self.dy), lerp(&self.weight))
    }
}

/// Warp one plane onto the reference grid; out-of-frame samples are `NaN`.
pub fn warp_plane(src: &Plane, field: &ShiftField) -> Vec<f32> {
    use rayon::prelude::*;
    let w = src.width;
    let mut out = vec![0f32; w * src.height];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let (sx, sy, _) = field.at(x, y);
            *o = src.sample_bicubic(x as f32 + sx, y as f32 + sy).unwrap_or(f32::NAN);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Broadband texture: a sum of random waves, like surface detail.
    fn texture(u: f32, v: f32) -> f32 {
        let mut rng = astro_core::rng::Rng::new(11);
        let mut t = 0.6;
        for _ in 0..40 {
            let k = rng.range(0.05, 1.2) as f32;
            let a = rng.range(0.0, std::f64::consts::TAU) as f32;
            let ph = rng.range(0.0, std::f64::consts::TAU) as f32;
            t += 0.02 / k.sqrt() * (k * (a.cos() * u + a.sin() * v) + ph).sin();
        }
        t
    }

    /// A textured disc centred at `(cx, cy)`.
    fn scene(w: usize, h: usize, cx: f32, cy: f32, r: f32) -> Plane {
        let mut p = Plane::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 - cx, y as f32 - cy);
                let d = (u * u + v * v).sqrt();
                let edge = ((r - d) / 1.5).clamp(0.0, 1.0);
                let tex = texture(u, v);
                p.data[y * w + x] = 0.02 + edge * tex;
            }
        }
        p
    }

    #[test]
    fn global_recovers_large_and_subpixel_shifts() {
        let reference = scene(200, 160, 90.0, 80.0, 40.0);
        let g = GlobalAligner::new(&reference, resolve_mode(SceneMode::Auto, &reference));
        for (sx, sy) in [(0.0, 0.0), (37.3, -21.6), (-12.75, 18.4)] {
            let f = scene(200, 160, 90.0 + sx, 80.0 + sy, 40.0);
            let e = g.shift(&f).unwrap();
            assert!((e.dx - sx).abs() < 0.15 && (e.dy - sy).abs() < 0.15, "{sx},{sy} → {e:?}");
        }
    }

    #[test]
    fn surface_mode_and_mode_detection() {
        let reference = scene(256, 256, 128.0, 128.0, 400.0);
        assert_eq!(resolve_mode(SceneMode::Auto, &reference), SceneMode::Surface);
        let g = GlobalAligner::new(&reference, SceneMode::Surface);
        let f = scene(256, 256, 131.4, 125.8, 400.0);
        let e = g.shift(&f).unwrap();
        assert!((e.dx - 3.4).abs() < 0.15 && (e.dy + 2.2).abs() < 0.15, "{e:?}");
    }

    #[test]
    fn aps_cover_the_disc_and_measure_local_shifts() {
        let reference = scene(200, 200, 100.0, 100.0, 70.0);
        let o = ApOptions { size: 32, max_deviation: 0.75, ..Default::default() };
        let aps = place_aps(&reference, &o);
        assert!(aps.len() > 10, "{}", aps.len());
        assert!(aps.iter().all(|a| (a.x - 100.0).hypot(a.y - 100.0) < 70.0 + 16.0));
        let m = MultiPointAligner::new(&reference, aps.clone(), &o);
        // Frame shifted by (5.3, -2.4) globally; the aligner is told (5, -2), so the APs see the rest.
        let f = scene(200, 200, 105.3, 97.6, 70.0);
        let s = m.measure(&f, 5.0, -2.0);
        let valid: Vec<(f32, f32)> = s.iter().flatten().copied().collect();
        assert!(valid.len() * 10 >= aps.len() * 8);
        let good = valid.iter().filter(|(dx, dy)| (dx - 0.3).abs() < 0.1 && (dy + 0.4).abs() < 0.1).count();
        assert!(good * 10 >= valid.len() * 9, "{good} of {}: {valid:?}", valid.len());
        assert!(valid.iter().all(|(dx, dy)| (dx - 0.3).abs() < 0.5 && (dy + 0.4).abs() < 0.5), "{valid:?}");
        let field = ShiftField::interpolate(200, 200, &aps, &s, None, 16, 5.0, -2.0);
        let (sx, sy, w) = field.at(100, 100);
        assert!((sx - 5.3).abs() < 0.25 && (sy + 2.4).abs() < 0.25 && (w - 1.0).abs() < 1e-5);
        let (sx, sy, _) = field.at(0, 0);
        assert!((sx - 5.0).abs() < 0.05 && (sy + 2.0).abs() < 0.05);
        let warped = warp_plane(&f, &field);
        let err = (90..110)
            .flat_map(|y| (90..110).map(move |x| (x, y)))
            .map(|(x, y)| (warped[y * 200 + x] - reference.at(x, y)).abs());
        assert!(err.fold(0f32, f32::max) < 0.03);
    }
}
