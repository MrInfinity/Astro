//! Image operations: star detection, debayering and previews.

use astro_calib::DebayerMethod;
use astro_core::CfaPattern;
use astro_stars::DetectOptions;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use crate::image::PyImage;
use crate::io::io_err;

pub(crate) fn parse_cfa(s: &str) -> PyResult<CfaPattern> {
    CfaPattern::parse(s)
        .ok_or_else(|| PyValueError::new_err(format!("unknown CFA pattern {s:?} (RGGB, BGGR, GRBG or GBRG)")))
}

fn parse_opt_cfa(s: Option<&str>) -> PyResult<Option<CfaPattern>> {
    s.map(parse_cfa).transpose()
}

/// `DetectOptions` fields that may be passed as extra keyword arguments.
const DETECT_KWARGS: &[&str] = &["border", "min_fwhm", "max_fwhm", "saturation", "mesh_tile"];

/// Detect and measure stars.
///
/// `cfa` names the Bayer pattern of a one-channel mosaic (measured on 2×2 superpixels).
/// Extra keyword arguments: `border`, `min_fwhm`, `max_fwhm`, `saturation`, `mesh_tile`.
/// Returns `{"stars": [{x, y, flux, peak, fwhm, hfr, eccentricity, theta, snr, saturated}, …],
/// "quality": {stars, fwhm, hfr, eccentricity, background, noise, snr, score}}`.
#[pyfunction]
#[pyo3(signature = (image, cfa = None, sigma = 5.0, max_stars = 3000, **options))]
pub(crate) fn detect_stars<'py>(
    py: Python<'py>,
    image: PyRef<'py, PyImage>,
    cfa: Option<&str>,
    sigma: f64,
    max_stars: usize,
    options: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyDict>> {
    let cfa = parse_opt_cfa(cfa)?;
    let mut opts: DetectOptions = match options {
        Some(d) => {
            for key in d.keys() {
                let key: String = key.extract()?;
                if !DETECT_KWARGS.contains(&key.as_str()) {
                    return Err(PyTypeError::new_err(format!(
                        "detect_stars() got an unexpected keyword argument {key:?} (allowed: {})",
                        DETECT_KWARGS.join(", ")
                    )));
                }
            }
            pythonize::depythonize(d.as_any())?
        }
        None => DetectOptions::default(),
    };
    if !(sigma.is_finite() && sigma > 0.0) {
        return Err(PyValueError::new_err("sigma must be a positive number"));
    }
    opts.sigma = sigma;
    opts.max_stars = max_stars;
    let img = &image.inner;
    if img.width() < 8 || img.height() < 8 {
        return Err(PyValueError::new_err("star detection needs an image of at least 8x8 pixels"));
    }
    let det = py.detach(|| astro_stars::detect(img, cfa, &opts));
    let out = PyDict::new(py);
    out.set_item("stars", pythonize::pythonize(py, &det.stars)?)?;
    out.set_item("quality", pythonize::pythonize(py, &det.quality)?)?;
    Ok(out)
}

/// Demosaic a one-channel CFA image into RGB. `method`: `"mhc"` (Malvar–He–Cutler) or `"bilinear"`.
#[pyfunction]
#[pyo3(signature = (image, pattern = "RGGB", method = "mhc"))]
pub(crate) fn debayer(py: Python<'_>, image: PyRef<'_, PyImage>, pattern: &str, method: &str) -> PyResult<PyImage> {
    let cfa = parse_cfa(pattern)?;
    let method = match method.trim().to_ascii_lowercase().as_str() {
        "mhc" | "malvar" => DebayerMethod::Mhc,
        "bilinear" => DebayerMethod::Bilinear,
        _ => return Err(PyValueError::new_err(format!("unknown debayer method {method:?} (mhc or bilinear)"))),
    };
    let img = &image.inner;
    if img.channels() != 1 {
        return Err(PyValueError::new_err(format!(
            "debayer expects a one-channel mosaic, got {} channels",
            img.channels()
        )));
    }
    if img.width() < 2 || img.height() < 2 {
        return Err(PyValueError::new_err("debayer needs an image of at least 2x2 pixels"));
    }
    Ok(PyImage::wrap(py.detach(|| astro_calib::debayer(img, cfa, method))))
}

/// Auto-stretched JPEG preview (debayered with 2×2 superpixels if `cfa` is given), no larger
/// than `max_dim` on its longest side.
#[pyfunction]
#[pyo3(signature = (image, cfa = None, max_dim = 1600, quality = 88))]
pub(crate) fn preview_jpeg<'py>(
    py: Python<'py>,
    image: PyRef<'py, PyImage>,
    cfa: Option<&str>,
    max_dim: usize,
    quality: u8,
) -> PyResult<Bound<'py, PyBytes>> {
    let cfa = parse_opt_cfa(cfa)?;
    let img = &image.inner;
    if cfa.is_some() && img.channels() == 1 && (img.width() < 2 || img.height() < 2) {
        return Err(PyValueError::new_err("a CFA preview needs an image of at least 2x2 pixels"));
    }
    let jpeg = py
        .detach(|| {
            let preview = astro_core::preview::auto_preview(img, cfa, max_dim.max(1));
            astro_io::export::encode_jpeg(&preview, quality)
        })
        .map_err(io_err)?;
    Ok(PyBytes::new(py, &jpeg))
}
