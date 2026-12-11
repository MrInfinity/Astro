//! `stack()`: the full pre-processing pipeline (feature `pipeline`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use astro_pipeline::{PipelineError, Progress, StackPlan};
use pyo3::exceptions::{PyKeyboardInterrupt, PyOSError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyString;

/// How often the calling thread wakes to check for Ctrl+C while the pipeline runs.
const SIGNAL_POLL: Duration = Duration::from_millis(100);

fn pipeline_err(e: PipelineError) -> PyErr {
    let msg = e.to_string();
    match e {
        PipelineError::Read(..) | PipelineError::Write(..) => PyOSError::new_err(msg),
        PipelineError::Invalid(_) => PyValueError::new_err(msg),
        PipelineError::Cancelled => PyKeyboardInterrupt::new_err(msg),
        _ => PyRuntimeError::new_err(msg),
    }
}

/// Run a stacking plan (a dict or a JSON string, see `astro_pipeline::StackPlan`).
///
/// The GIL is released while the pipeline runs on a worker thread. `progress`, if given, is
/// called on the calling thread as `progress({"stage", "fraction", "message"})`. Ctrl+C
/// (KeyboardInterrupt) or an exception raised by `progress` cancels the run and is re-raised.
/// Returns the `StackResult` as a dict.
#[pyfunction]
#[pyo3(signature = (plan, progress = None))]
pub(crate) fn stack<'py>(
    py: Python<'py>,
    plan: &Bound<'py, PyAny>,
    progress: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let plan: StackPlan = if let Ok(s) = plan.cast::<PyString>() {
        serde_json::from_str(&s.to_cow()?).map_err(|e| PyValueError::new_err(format!("invalid plan JSON: {e}")))?
    } else {
        pythonize::depythonize(plan).map_err(|e| PyValueError::new_err(format!("invalid plan: {e}")))?
    };
    if let Some(cb) = &progress
        && !cb.is_callable()
    {
        return Err(PyTypeError::new_err("progress must be callable or None"));
    }
    let callback: Option<Py<PyAny>> = progress.map(Bound::unbind);
    let cancel = AtomicBool::new(false);
    let py_error: Mutex<Option<PyErr>> = Mutex::new(None);

    let result = py.detach(|| {
        let (tx, rx) = mpsc::channel::<Progress>();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let report = move |p: Progress| {
                    let _ = tx.send(p);
                };
                astro_pipeline::run(&plan, &report, &cancel)
            });
            // Pump progress events and poll for signals until the worker drops its sender.
            loop {
                let event = match rx.recv_timeout(SIGNAL_POLL) {
                    Ok(p) => Some(p),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                if cancel.load(Ordering::Relaxed) {
                    continue; // drain until the worker stops
                }
                let outcome = Python::attach(|py| -> PyResult<()> {
                    py.check_signals()?;
                    if let (Some(p), Some(cb)) = (event, &callback) {
                        cb.call1(py, (pythonize::pythonize(py, &p)?,))?;
                    }
                    Ok(())
                });
                if let Err(e) = outcome {
                    *py_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    });

    if let Some(e) = py_error.into_inner().unwrap_or_else(|p| p.into_inner()) {
        return Err(e);
    }
    let result = result.map_err(pipeline_err)?;
    Ok(pythonize::pythonize(py, &result)?)
}
