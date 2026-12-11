//! Uniform-grid spatial index for fixed-radius nearest-neighbour queries on star positions.

/// Points bucketed into square cells (compressed-row layout), cell side ≥ the query radius
/// so a query touches at most 3×3 cells.
pub(crate) struct Grid<'a> {
    pts: &'a [(f64, f64)],
    x0: f64,
    y0: f64,
    inv_cell: f64,
    nx: usize,
    ny: usize,
    /// `start[c]..start[c + 1]` indexes `items` for cell `c`.
    start: Vec<u32>,
    items: Vec<u32>,
}

/// Upper bound on cells per axis, so wildly spread points (e.g. a bad polynomial
/// extrapolation) cannot allocate an enormous grid.
const MAX_CELLS_PER_AXIS: f64 = 2048.0;

impl<'a> Grid<'a> {
    /// Index `pts` (non-finite points are ignored) for queries of radius up to `radius`.
    pub(crate) fn new(pts: &'a [(f64, f64)], radius: f64) -> Self {
        let finite = |p: &&(f64, f64)| p.0.is_finite() && p.1.is_finite();
        let n = pts.iter().filter(finite).count();
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for p in pts.iter().filter(finite) {
            (x0, y0, x1, y1) = (x0.min(p.0), y0.min(p.1), x1.max(p.0), y1.max(p.1));
        }
        if n == 0 {
            return Self { pts, x0: 0.0, y0: 0.0, inv_cell: 1.0, nx: 1, ny: 1, start: vec![0, 0], items: Vec::new() };
        }
        let (w, h) = (x1 - x0, y1 - y0);
        let cell = radius
            .max((w.max(1.0) * h.max(1.0) / n as f64).sqrt())
            .max(w / MAX_CELLS_PER_AXIS)
            .max(h / MAX_CELLS_PER_AXIS)
            .max(1e-6);
        let inv_cell = 1.0 / cell;
        let nx = (w * inv_cell) as usize + 1;
        let ny = (h * inv_cell) as usize + 1;
        let cell_of = |p: &(f64, f64)| {
            let cx = (((p.0 - x0) * inv_cell) as usize).min(nx - 1);
            let cy = (((p.1 - y0) * inv_cell) as usize).min(ny - 1);
            cy * nx + cx
        };
        let mut start = vec![0u32; nx * ny + 1];
        for p in pts.iter().filter(finite) {
            start[cell_of(p) + 1] += 1;
        }
        for c in 0..nx * ny {
            start[c + 1] += start[c];
        }
        let mut fill = start.clone();
        let mut items = vec![0u32; n];
        for (i, p) in pts.iter().enumerate().filter(|(_, p)| finite(p)) {
            let c = cell_of(p);
            items[fill[c] as usize] = i as u32;
            fill[c] += 1;
        }
        Self { pts, x0, y0, inv_cell, nx, ny, start, items }
    }

    /// Index and squared distance of the point nearest `(x, y)` within `radius`
    /// (ties go to the lower index).
    pub(crate) fn nearest(&self, x: f64, y: f64, radius: f64) -> Option<(usize, f64)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let range = |c: f64, origin: f64, n: usize| {
            let lo = ((c - radius - origin) * self.inv_cell).floor();
            let hi = ((c + radius - origin) * self.inv_cell).floor();
            if hi < 0.0 || lo > (n - 1) as f64 { None } else { Some((lo.max(0.0) as usize, (hi as usize).min(n - 1))) }
        };
        let (cx0, cx1) = range(x, self.x0, self.nx)?;
        let (cy0, cy1) = range(y, self.y0, self.ny)?;
        let mut best: Option<(usize, f64)> = None;
        let r2 = radius * radius;
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                let c = cy * self.nx + cx;
                for &i in &self.items[self.start[c] as usize..self.start[c + 1] as usize] {
                    let p = self.pts[i as usize];
                    let d2 = (p.0 - x).powi(2) + (p.1 - y).powi(2);
                    let better = match best {
                        None => true,
                        Some((bi, bd)) => d2 < bd || (d2 == bd && (i as usize) < bi),
                    };
                    if d2 <= r2 && better {
                        best = Some((i as usize, d2));
                    }
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    #[test]
    fn matches_brute_force() {
        let mut rng = Rng::new(7);
        let mut pts: Vec<(f64, f64)> = (0..500).map(|_| (rng.range(-50.0, 3000.0), rng.range(0.0, 2000.0))).collect();
        pts.push((f64::NAN, 3.0));
        for radius in [0.5, 2.0, 25.0] {
            let grid = Grid::new(&pts, radius);
            for _ in 0..2000 {
                let (x, y) = (rng.range(-100.0, 3100.0), rng.range(-100.0, 2100.0));
                let brute = pts
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (i, (p.0 - x).powi(2) + (p.1 - y).powi(2)))
                    .filter(|(_, d2)| *d2 <= radius * radius)
                    .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
                assert_eq!(grid.nearest(x, y, radius), brute);
            }
        }
    }

    #[test]
    fn empty_and_degenerate() {
        let none: Vec<(f64, f64)> = vec![(f64::NAN, 0.0)];
        assert_eq!(Grid::new(&none, 1.0).nearest(0.0, 0.0, 1.0), None);
        let one = vec![(5.0, 5.0)];
        let g = Grid::new(&one, 2.0);
        assert_eq!(g.nearest(6.0, 5.0, 2.0), Some((0, 1.0)));
        assert_eq!(g.nearest(8.0, 5.0, 2.0), None);
        let far = vec![(0.0, 0.0), (1e15, -1e15)];
        assert_eq!(Grid::new(&far, 2.0).nearest(0.5, 0.0, 2.0), Some((0, 0.25)));
    }
}
