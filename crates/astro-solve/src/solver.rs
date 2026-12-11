//! External plate solvers.
//!
//! **ASTAP** (Han Kleijn; <https://www.hnsky.org/astap.htm>) is run as
//! `astap -f <image> -r <radius> -fov <height°> [-ra <h> -spd <dec+90>] -z <downsample> -wcs`
//! and writes `<image>.ini` (solution summary) and `<image>.wcs` next to the input. ASTAP and its
//! star database (e.g. D50 for the RedCat's 5° field) are installed by the user.
//!
//! **astrometry.net** `solve-field` (Lang et al. 2010, AJ 139, 1782) is supported for Linux/WSL
//! setups with local index files.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use astro_core::Header;
use serde::{Deserialize, Serialize};

use crate::wcs::{Wcs, WcsSummary};

#[derive(Debug, thiserror::Error)]
pub enum SolveError {
    #[error("solver not found: {0}")]
    NotFound(String),
    #[error("could not run {0}: {1}")]
    Launch(String, std::io::Error),
    #[error("no solution: {0}")]
    NoSolution(String),
    #[error("timed out after {0:?}")]
    Timeout(Duration),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Output(String),
}

/// Prior knowledge that speeds up solving.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SolveHint {
    pub ra_deg: Option<f64>,
    pub dec_deg: Option<f64>,
    /// Search radius around the hint (degrees); blind if no position.
    pub radius_deg: Option<f64>,
    /// Field height (degrees) or pixel scale; either helps.
    pub fov_height_deg: Option<f64>,
    pub scale_arcsec: Option<f64>,
    /// Downsampling factor (0 = solver default).
    pub downsample: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Solution {
    pub wcs: Wcs,
    pub summary: WcsSummary,
    pub solver: String,
    pub seconds: f64,
}

pub trait PlateSolver: Send + Sync {
    fn name(&self) -> &str;
    /// Solve the image at `path` (`width × height` pixels as stored in the file).
    fn solve(
        &self,
        path: &Path,
        width: usize,
        height: usize,
        hint: &SolveHint,
        cancel: &AtomicBool,
    ) -> Result<Solution, SolveError>;
}

/// Run a command with a timeout and cancellation; returns (status success, stdout+stderr).
fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    cancel: &AtomicBool,
    label: &str,
) -> Result<(bool, String), SolveError> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| SolveError::Launch(label.into(), e))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| SolveError::Launch(label.into(), e))? {
            let out = child.wait_with_output().map_err(|e| SolveError::Launch(label.into(), e))?;
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return Ok((status.success(), text));
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            return Err(SolveError::Cancelled);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            return Err(SolveError::Timeout(timeout));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// ASTAP command-line solver.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AstapSolver {
    pub executable: PathBuf,
    /// Star database folder or name (`-d`); `None` uses ASTAP's configured default.
    pub database: Option<PathBuf>,
    pub timeout_s: u64,
}

impl AstapSolver {
    /// Look for ASTAP on PATH and in its default install locations.
    pub fn find() -> Option<Self> {
        let names: &[&str] = if cfg!(windows) { &["astap_cli.exe", "astap.exe"] } else { &["astap_cli", "astap"] };
        let mut dirs: Vec<PathBuf> =
            std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        if cfg!(windows) {
            dirs.push(PathBuf::from(r"C:\Program Files\astap"));
            dirs.push(PathBuf::from(r"C:\Program Files (x86)\astap"));
        } else {
            dirs.push(PathBuf::from("/opt/astap"));
            dirs.push(PathBuf::from("/usr/local/bin"));
        }
        for d in dirs {
            for n in names {
                let p = d.join(n);
                if p.is_file() {
                    return Some(Self { executable: p, database: None, timeout_s: 120 });
                }
            }
        }
        None
    }

    /// Command-line arguments for a solve (exposed for tests and logging).
    pub fn args(&self, path: &Path, hint: &SolveHint) -> Vec<String> {
        let mut a = vec!["-f".to_string(), path.display().to_string()];
        if let (Some(ra), Some(dec)) = (hint.ra_deg, hint.dec_deg) {
            a.extend(["-ra".into(), format!("{:.6}", ra / 15.0), "-spd".into(), format!("{:.6}", dec + 90.0)]);
            a.extend(["-r".into(), format!("{:.1}", hint.radius_deg.unwrap_or(10.0))]);
        } else {
            a.extend(["-r".into(), "180".into()]);
        }
        if let Some(f) = hint.fov_height_deg {
            a.extend(["-fov".into(), format!("{f:.4}")]);
        } else {
            a.extend(["-fov".into(), "0".into()]); // 0 = let ASTAP determine it
        }
        if hint.downsample > 0 {
            a.extend(["-z".into(), hint.downsample.to_string()]);
        }
        if let Some(d) = &self.database {
            a.extend(["-d".into(), d.display().to_string()]);
        }
        a.push("-wcs".into());
        a
    }
}

/// Parse ASTAP's `.ini` result file.
pub fn parse_astap_ini(text: &str) -> Result<Wcs, SolveError> {
    let get = |k: &str| -> Option<&str> {
        text.lines().find_map(|l| {
            let (key, v) = l.split_once('=')?;
            (key.trim().eq_ignore_ascii_case(k)).then(|| v.trim())
        })
    };
    let num = |k: &str| get(k).and_then(|v| v.parse::<f64>().ok());
    if get("PLTSOLVD").is_none_or(|v| !v.eq_ignore_ascii_case("T")) {
        let msg = get("ERROR").or(get("WARNING")).unwrap_or("ASTAP did not solve the image");
        return Err(SolveError::NoSolution(msg.to_string()));
    }
    let need = |k: &str| num(k).ok_or_else(|| SolveError::Output(format!("ASTAP result lacks {k}")));
    let cd = match (num("CD1_1"), num("CD2_2")) {
        (Some(a), Some(d)) => [[a, num("CD1_2").unwrap_or(0.0)], [num("CD2_1").unwrap_or(0.0), d]],
        _ => {
            let (c1, c2) = (need("CDELT1")?, need("CDELT2")?);
            let r = num("CROTA2").unwrap_or(0.0).to_radians();
            [[c1 * r.cos(), -c2 * r.sin()], [c1 * r.sin(), c2 * r.cos()]]
        }
    };
    Ok(Wcs { crval: [need("CRVAL1")?, need("CRVAL2")?], crpix: [need("CRPIX1")?, need("CRPIX2")?], cd, sip: None })
}

impl PlateSolver for AstapSolver {
    fn name(&self) -> &str {
        "astap"
    }

    fn solve(
        &self,
        path: &Path,
        width: usize,
        height: usize,
        hint: &SolveHint,
        cancel: &AtomicBool,
    ) -> Result<Solution, SolveError> {
        if !self.executable.is_file() {
            return Err(SolveError::NotFound(self.executable.display().to_string()));
        }
        let ini = path.with_extension("ini");
        let wcs_file = path.with_extension("wcs");
        let _ = std::fs::remove_file(&ini);
        let started = Instant::now();
        let mut cmd = Command::new(&self.executable);
        cmd.args(self.args(path, hint));
        let (_, output) = run_with_timeout(cmd, Duration::from_secs(self.timeout_s), cancel, "astap")?;
        let text = std::fs::read_to_string(&ini)
            .map_err(|_| SolveError::NoSolution(format!("ASTAP wrote no result: {}", output.trim())))?;
        // Prefer the full WCS header (may contain SIP) when present.
        let wcs = std::fs::read(&wcs_file).ok().and_then(|b| parse_header_cards(&b)).and_then(|h| Wcs::from_header(&h));
        let wcs = match wcs {
            Some(w) => w,
            None => parse_astap_ini(&text)?,
        };
        let summary = wcs.summary(width, height);
        Ok(Solution { wcs, summary, solver: "astap".into(), seconds: started.elapsed().as_secs_f64() })
    }
}

/// Local astrometry.net `solve-field`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AstrometryNetSolver {
    pub executable: PathBuf,
    pub timeout_s: u64,
}

impl AstrometryNetSolver {
    pub fn args(&self, path: &Path, out_dir: &Path, hint: &SolveHint) -> Vec<String> {
        let mut a: Vec<String> =
            ["--overwrite", "--no-plots", "--no-remove-lines", "--uniformize", "0", "--new-fits", "none"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        a.extend(["--dir".into(), out_dir.display().to_string()]);
        if let Some(s) = hint.scale_arcsec {
            a.extend([
                "--scale-units".into(),
                "arcsecperpix".into(),
                "--scale-low".into(),
                format!("{:.3}", s * 0.9),
                "--scale-high".into(),
                format!("{:.3}", s * 1.1),
            ]);
        }
        if let (Some(ra), Some(dec)) = (hint.ra_deg, hint.dec_deg) {
            a.extend([
                "--ra".into(),
                format!("{ra:.6}"),
                "--dec".into(),
                format!("{dec:.6}"),
                "--radius".into(),
                format!("{:.2}", hint.radius_deg.unwrap_or(10.0)),
            ]);
        }
        if hint.downsample > 0 {
            a.extend(["--downsample".into(), hint.downsample.to_string()]);
        }
        a.push(path.display().to_string());
        a
    }
}

impl PlateSolver for AstrometryNetSolver {
    fn name(&self) -> &str {
        "astrometry.net"
    }

    fn solve(
        &self,
        path: &Path,
        width: usize,
        height: usize,
        hint: &SolveHint,
        cancel: &AtomicBool,
    ) -> Result<Solution, SolveError> {
        let out = std::env::temp_dir().join(format!("astro-solve-{}", std::process::id()));
        std::fs::create_dir_all(&out).map_err(|e| SolveError::Launch("solve-field".into(), e))?;
        let started = Instant::now();
        let mut cmd = Command::new(&self.executable);
        cmd.args(self.args(path, &out, hint));
        let (ok, text) = run_with_timeout(cmd, Duration::from_secs(self.timeout_s), cancel, "solve-field")?;
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let wcs_path = out.join(format!("{stem}.wcs"));
        let bytes = std::fs::read(&wcs_path).map_err(|_| {
            SolveError::NoSolution(if ok {
                "no solution".into()
            } else {
                text.lines().last().unwrap_or("").to_string()
            })
        })?;
        let _ = std::fs::remove_dir_all(&out);
        let h = parse_header_cards(&bytes).ok_or_else(|| SolveError::Output("unreadable .wcs".into()))?;
        let wcs = Wcs::from_header(&h).ok_or_else(|| SolveError::Output(".wcs lacks a TAN WCS".into()))?;
        let summary = wcs.summary(width, height);
        Ok(Solution { wcs, summary, solver: "astrometry.net".into(), seconds: started.elapsed().as_secs_f64() })
    }
}

/// Parse a bare FITS header (80-character cards, with or without newlines) into a [`Header`].
pub fn parse_header_cards(bytes: &[u8]) -> Option<Header> {
    let text = String::from_utf8_lossy(bytes);
    let cards: Vec<String> = if text.contains('\n') {
        text.lines().map(|l| l.to_string()).collect()
    } else {
        text.as_bytes().chunks(80).map(|c| String::from_utf8_lossy(c).into_owned()).collect()
    };
    let mut h = Header::new();
    for card in cards {
        let key = card.get(..8).unwrap_or(&card).trim().to_string();
        if key.is_empty() || key == "END" || key == "COMMENT" || key == "HISTORY" {
            if key == "END" {
                break;
            }
            continue;
        }
        if card.get(8..10) != Some("= ") {
            continue;
        }
        let rest = &card[10..];
        // Strip a trailing comment outside quotes.
        let mut in_q = false;
        let mut end = rest.len();
        for (i, ch) in rest.char_indices() {
            match ch {
                '\'' => in_q = !in_q,
                '/' if !in_q => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let raw = rest[..end].trim();
        if let Some(s) = raw.strip_prefix('\'') {
            h.set(&key, s.trim_end_matches('\'').trim_end(), None);
        } else if raw == "T" || raw == "F" {
            h.set(&key, raw == "T", None);
        } else if let Ok(i) = raw.parse::<i64>() {
            h.set(&key, i, None);
        } else if let Ok(f) = raw.replace('D', "E").parse::<f64>() {
            h.set(&key, f, None);
        }
    }
    (!h.is_empty()).then_some(h)
}

/// A solver that returns a known WCS, for simulation and tests.
pub struct FixedSolver(pub Box<dyn Fn() -> Option<Wcs> + Send + Sync>);

impl PlateSolver for FixedSolver {
    fn name(&self) -> &str {
        "simulated"
    }
    fn solve(
        &self,
        _: &Path,
        width: usize,
        height: usize,
        _: &SolveHint,
        _: &AtomicBool,
    ) -> Result<Solution, SolveError> {
        let wcs = (self.0)().ok_or_else(|| SolveError::NoSolution("simulated failure".into()))?;
        let summary = wcs.summary(width, height);
        Ok(Solution { wcs, summary, solver: "simulated".into(), seconds: 0.0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INI: &str = "PLTSOLVD=T\nCRPIX1= 3.0005000000000000E+003\nCRPIX2= 2.0005000000000000E+003\nCRVAL1= 8.3822083000000000E+001\nCRVAL2=-5.3911110000000000E+000\nCDELT1=-8.9166666000000000E-004\nCDELT2= 8.9166666000000000E-004\nCROTA1= 1.2000000000000000E+001\nCROTA2= 1.2000000000000000E+001\nCD1_1=-8.7218000000000000E-004\nCD1_2= 1.8538000000000000E-004\nCD2_1= 1.8538000000000000E-004\nCD2_2= 8.7218000000000000E-004\nCMDLINE=astap -f m42.fits\n";

    #[test]
    fn parses_astap_ini() {
        let w = parse_astap_ini(INI).unwrap();
        assert!((w.crval[0] - 83.822083).abs() < 1e-9);
        assert!((w.crpix[1] - 2000.5).abs() < 1e-9);
        let s = w.summary(6000, 4000);
        assert!((s.scale_arcsec - 3.21).abs() < 0.01, "{}", s.scale_arcsec);
        let err = parse_astap_ini("PLTSOLVD=F\nERROR=Not enough stars\n").unwrap_err();
        assert!(err.to_string().contains("Not enough stars"));
    }

    #[test]
    fn astap_args_and_header_cards() {
        let s = AstapSolver { executable: "astap".into(), database: None, timeout_s: 5 };
        let a = s.args(
            Path::new("x.fits"),
            &SolveHint { ra_deg: Some(83.82), dec_deg: Some(-5.39), fov_height_deg: Some(3.57), ..Default::default() },
        );
        let joined = a.join(" ");
        assert!(
            joined.contains("-ra 5.588000") && joined.contains("-spd 84.610000") && joined.contains("-fov 3.5700"),
            "{joined}"
        );
        let mut card = String::new();
        for (k, v) in [
            ("CTYPE1", "'RA---TAN'"),
            ("CRVAL1", "83.8"),
            ("CRVAL2", "-5.4"),
            ("CRPIX1", "10"),
            ("CRPIX2", "10"),
            ("CD1_1", "-0.001"),
            ("CD2_2", "0.001"),
        ] {
            card.push_str(&format!("{k:<8}= {v:>20} / c{}", " ".repeat(80 - 8 - 2 - 20 - 4)));
        }
        card.push_str(&format!("{:<80}", "END"));
        let h = parse_header_cards(card.as_bytes()).unwrap();
        let w = Wcs::from_header(&h).unwrap();
        assert!((w.cd[0][0] + 0.001).abs() < 1e-12);
    }

    #[test]
    fn missing_solver_reports_not_found() {
        let s = AstapSolver { executable: "Z:/definitely/not/astap.exe".into(), database: None, timeout_s: 1 };
        let e = s.solve(Path::new("x.fits"), 10, 10, &SolveHint::default(), &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(e, SolveError::NotFound(_)));
    }
}
