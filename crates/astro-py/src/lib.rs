//! Python bindings for astro-app (PyO3, stable ABI ≥ 3.9).
//!
//! Builds the extension module `astro_app._native`; the pure-Python package in
//! `python/astro_app` re-exports it. See `python/README.md`.

mod image;
mod io;
mod ops;
#[cfg(feature = "pipeline")]
mod pipeline;

use pyo3::prelude::*;

pub use image::PyImage;

#[pymodule]
#[pyo3(name = "_native")]
fn native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("HAS_PIPELINE", cfg!(feature = "pipeline"))?;
    m.add_class::<PyImage>()?;
    m.add_function(wrap_pyfunction!(io::read, m)?)?;
    m.add_function(wrap_pyfunction!(io::write, m)?)?;
    m.add_function(wrap_pyfunction!(ops::detect_stars, m)?)?;
    m.add_function(wrap_pyfunction!(ops::debayer, m)?)?;
    m.add_function(wrap_pyfunction!(ops::preview_jpeg, m)?)?;
    #[cfg(feature = "pipeline")]
    m.add_function(wrap_pyfunction!(pipeline::stack, m)?)?;
    Ok(())
}
