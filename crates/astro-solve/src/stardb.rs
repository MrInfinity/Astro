//! Reader for ASTAP's star databases in the "1476" format (D05, D20, D50, D80, G05; Gaia DR3).
//!
//! Format (described in Appendix 3 of the ASTAP documentation, hnsky.org/astap.htm, and
//! checked against the D50 files):
//! - The sky is split into 1476 cells in 36 declination rings of 90/17.5 ≈ 5.143° (polar caps
//!   are one cell each), with 1, 3, 9, 15, … cells per ring; one file per cell, named
//!   `<db>_<ring:02><cell:02>.1476` (e.g. `d50_1001.1476`).
//! - A 110-byte text header; byte 110 (index 109) holds the record size (5 or 6).
//! - Records, brightest first in 0.1 mag steps. A record starting `FF FF FF` is a marker that
//!   sets the high Dec byte (`b3 − 128`) and the magnitude (`(b4 − 16) / 10`) for the stars
//!   after it. A star record is RA as a 3-byte little-endian unsigned (24 h / (2²⁴ − 1)) and
//!   the low two bytes of Dec, a 3-byte two's-complement value scaled 90° / (2²³ − 1).
//!
//! We use the database only to render realistic simulated frames and to check plate solving
//! end to end; the files themselves are user-installed and never redistributed.

use std::path::{Path, PathBuf};

/// Cells per declination ring, south to north (sums to 1476).
const CELLS: [u32; 36] = [
    1, 3, 9, 15, 21, 27, 33, 38, 43, 48, 52, 56, 60, 63, 65, 67, 68, 69, 69, 68, 67, 65, 63, 60, 56, 52, 48, 43, 38,
    33, 27, 21, 15, 9, 3, 1,
];
const RING_HEIGHT: f64 = 90.0 / 17.5;

/// One catalog star.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DbStar {
    pub ra_deg: f64,
    pub dec_deg: f64,
    /// Magnitude (Gaia BP for the D-series).
    pub mag: f64,
}

/// An installed star database.
#[derive(Clone, Debug)]
pub struct StarDatabase {
    dir: PathBuf,
    prefix: String,
}

/// Declination limits of ring `r` (0-based, south to north).
fn ring_bounds(r: usize) -> (f64, f64) {
    let edge = |i: usize| -> f64 {
        match i {
            0 => -90.0,
            36 => 90.0,
            i => -90.0 + RING_HEIGHT / 2.0 + (i - 1) as f64 * RING_HEIGHT,
        }
    };
    (edge(r), edge(r + 1))
}

impl StarDatabase {
    /// Open the database in `dir`, detecting its prefix (`d50`, `d20`, …). With several
    /// databases installed, the densest (d80, d50, d20, d05, g05) wins.
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        for prefix in ["d80", "d50", "d20", "d05", "g05"] {
            if dir.join(format!("{prefix}_0101.1476")).is_file() {
                return Ok(Self { dir: dir.to_owned(), prefix: prefix.into() });
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no ASTAP 1476-format star database (d50_0101.1476, …) in {}", dir.display()),
        ))
    }

    /// Database name, e.g. `d50`.
    pub fn name(&self) -> &str {
        &self.prefix
    }

    fn path(&self, ring: usize, cell: u32) -> PathBuf {
        self.dir.join(format!("{}_{:02}{:02}.1476", self.prefix, ring + 1, cell + 1))
    }

    /// All stars of one cell file.
    pub fn read_cell(&self, ring: usize, cell: u32) -> std::io::Result<Vec<DbStar>> {
        parse(&std::fs::read(self.path(ring, cell))?)
    }

    /// Stars within `radius_deg` of a position, brighter than `mag_limit`.
    pub fn cone(&self, ra_deg: f64, dec_deg: f64, radius_deg: f64, mag_limit: f64) -> std::io::Result<Vec<DbStar>> {
        let (lo, hi) = (dec_deg - radius_deg, dec_deg + radius_deg);
        let cos_r = radius_deg.to_radians().cos();
        let (sd, cd) = dec_deg.to_radians().sin_cos();
        let mut out = Vec::new();
        for (ring, &n) in CELLS.iter().enumerate() {
            let (d0, d1) = ring_bounds(ring);
            if d1 < lo || d0 > hi {
                continue;
            }
            // RA half-width of the cone at the ring's edge closest to the pole, plus a cell of
            // margin; near the poles take the whole ring.
            let pole_dec = d0.abs().max(d1.abs()).min(89.9);
            let half =
                if lo <= -89.0 || hi >= 89.0 { 180.0 } else { (radius_deg / pole_dec.to_radians().cos()).min(180.0) };
            let width = 360.0 / f64::from(n);
            for cell in 0..n {
                let centre = (f64::from(cell) + 0.5) * width;
                let mut d = (centre - ra_deg).rem_euclid(360.0);
                if d > 180.0 {
                    d = 360.0 - d;
                }
                if d > half + width {
                    continue;
                }
                for s in self.read_cell(ring, cell)? {
                    if s.mag > mag_limit {
                        continue;
                    }
                    let (ss, cs) = s.dec_deg.to_radians().sin_cos();
                    let c = sd * ss + cd * cs * (s.ra_deg - ra_deg).to_radians().cos();
                    if c >= cos_r {
                        out.push(s);
                    }
                }
            }
        }
        out.sort_by(|a, b| a.mag.total_cmp(&b.mag));
        Ok(out)
    }
}

/// Parse one `.1476` file.
pub fn parse(bytes: &[u8]) -> std::io::Result<Vec<DbStar>> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    if bytes.len() < 110 {
        return Err(bad("star database file shorter than its header"));
    }
    let rec = bytes[109] as usize;
    if !(5..=6).contains(&rec) {
        return Err(bad("unsupported star database record size"));
    }
    let (mut dec9, mut mag) = (0i32, 0.0f64);
    let mut out = Vec::with_capacity((bytes.len() - 110) / rec);
    for r in bytes[110..].chunks_exact(rec) {
        if r[0] == 0xFF && r[1] == 0xFF && r[2] == 0xFF {
            dec9 = i32::from(r[3]) - 128;
            mag = (f64::from(r[4]) - 16.0) / 10.0;
            continue;
        }
        let ra = u32::from(r[0]) | u32::from(r[1]) << 8 | u32::from(r[2]) << 16;
        let dec = dec9 * 65536 + (i32::from(r[3]) | i32::from(r[4]) << 8);
        out.push(DbStar {
            ra_deg: f64::from(ra) * 360.0 / 16_777_215.0,
            dec_deg: f64::from(dec) * 90.0 / 8_388_607.0,
            mag,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_cover_the_sky() {
        assert_eq!(CELLS.iter().sum::<u32>(), 1476);
        assert_eq!(ring_bounds(0), (-90.0, -90.0 + RING_HEIGHT / 2.0));
        assert!((ring_bounds(35).0 - (90.0 - RING_HEIGHT / 2.0)).abs() < 1e-9);
        assert_eq!(ring_bounds(35).1, 90.0);
    }

    #[test]
    fn decodes_the_documented_example() {
        // Sirius from the format description: RA C3 06 48, Dec D7 39 with high byte E8 (−24),
        // magnitude −1.0, preceded by its marker record (dec9 −24 → stored 104 = 0x68).
        let mut f = vec![b' '; 109];
        f.push(5);
        f.extend([0xFF, 0xFF, 0xFF, 0x68, 0x06]);
        f.extend([0xC3, 0x06, 0x48, 0xD7, 0x39]);
        let s = parse(&f).unwrap();
        assert_eq!(s.len(), 1);
        assert!((s[0].ra_deg / 15.0 - 6.752_476_62).abs() < 1e-6, "{}", s[0].ra_deg / 15.0);
        assert!((s[0].dec_deg - -16.716_140_1).abs() < 1e-5, "{}", s[0].dec_deg);
        assert_eq!(s[0].mag, -1.0);
    }

    /// Runs against an installed database when `ASTAP_DB` points at it.
    #[test]
    fn installed_database_cells_match_their_bounds() {
        let Ok(dir) = std::env::var("ASTAP_DB") else { return };
        let db = StarDatabase::open(Path::new(&dir)).unwrap();
        for (ring, cell) in [(0usize, 0u32), (9, 0), (9, 20), (17, 34), (18, 0), (25, 51), (35, 0)] {
            let (d0, d1) = ring_bounds(ring);
            let stars = db.read_cell(ring, cell).unwrap();
            assert!(!stars.is_empty());
            for s in &stars {
                assert!(s.dec_deg >= d0 - 1e-3 && s.dec_deg <= d1 + 1e-3, "ring {ring}: dec {}", s.dec_deg);
            }
            if CELLS[ring] > 1 {
                let w = 360.0 / f64::from(CELLS[ring]);
                for s in &stars {
                    let lo = f64::from(cell) * w;
                    assert!(
                        s.ra_deg >= lo - 1e-3 && s.ra_deg <= lo + w + 1e-3,
                        "ring {ring} cell {cell}: ra {}",
                        s.ra_deg
                    );
                }
            }
        }
        // Orion's belt area: Alnilam (ε Ori, RA 84.05°, Dec −1.20°, V 1.7) is among the brightest.
        let near = db.cone(84.05, -1.20, 0.05, 4.0).unwrap();
        assert!(!near.is_empty(), "Alnilam not found");
    }
}
