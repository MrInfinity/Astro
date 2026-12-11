//! ONNX Runtime backend (cargo feature `onnx`).
//!
//! ONNX Runtime is loaded at run time (`ort` with `load-dynamic`): nothing is downloaded or
//! linked at build time. The library comes from the `runtime` parameter, else the
//! `ASTRO_ONNXRUNTIME` environment variable, else `onnxruntime.dll` / `libonnxruntime.so` /
//! `libonnxruntime.dylib` on the normal library search path. The model comes from the `model`
//! parameter or `ASTRO_STARNET_MODEL`. Execution providers: DirectML on Windows (when the
//! loaded onnxruntime build includes it; otherwise registration fails silently), then CPU.
//!
//! Input shape, layout and tile size are read from the model's first input; a dynamic spatial
//! size uses the `tile` parameter.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use astro_core::Image;
use ort::session::Session;
use ort::value::Tensor;

use super::model::{ModelSpec, run_model};
use super::{Layout, ModelOutput, Normalization, Progress, StarRemoveParams, StarRemover, StretchMode};
use crate::{PostError, Result, invalid};

/// Environment variable naming the ONNX Runtime library.
pub const ENV_RUNTIME: &str = "ASTRO_ONNXRUNTIME";
/// Environment variable naming the default star-removal model.
pub const ENV_MODEL: &str = "ASTRO_STARNET_MODEL";

/// The library that was loaded (ONNX Runtime can be loaded only once per process).
static LOADED: Mutex<Option<PathBuf>> = Mutex::new(None);

fn default_runtime() -> PathBuf {
    if let Some(p) = std::env::var_os(ENV_RUNTIME).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    PathBuf::from(if cfg!(windows) {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    })
}

fn onnx_err(e: impl std::fmt::Display) -> PostError {
    PostError::Numerical(format!("ONNX Runtime: {e}"))
}

fn ensure_runtime(path: &PathBuf) -> Result<()> {
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = loaded.as_ref() {
        if p != path {
            log_mismatch(p, path);
        }
        return Ok(());
    }
    let builder = ort::init_from(path).map_err(|e| {
        PostError::InvalidInput(format!(
            "could not load ONNX Runtime from `{}`: {e} (set {ENV_RUNTIME} or the `runtime` parameter)",
            path.display()
        ))
    })?;
    let _ = builder.with_name("astro-app").commit();
    *loaded = Some(path.clone());
    Ok(())
}

fn log_mismatch(loaded: &std::path::Path, wanted: &std::path::Path) {
    eprintln!(
        "astro-post: ONNX Runtime already loaded from `{}`; ignoring `{}` (restart to switch)",
        loaded.display(),
        wanted.display()
    );
}

/// StarNet-compatible ONNX model backend.
#[derive(Clone, Debug)]
pub struct OnnxRemover {
    pub model: PathBuf,
    pub runtime: PathBuf,
    pub tile: usize,
    pub overlap: usize,
    pub normalization: Normalization,
    pub layout: Layout,
    pub output: ModelOutput,
    pub stretch: StretchMode,
}

impl OnnxRemover {
    pub fn from_params(p: &StarRemoveParams) -> Result<Self> {
        let model = match &p.model {
            Some(m) if !m.trim().is_empty() => PathBuf::from(m),
            _ => std::env::var_os(ENV_MODEL).filter(|m| !m.is_empty()).map(PathBuf::from).ok_or_else(|| {
                invalid("stars.remove@1", format!("no model: set the `model` parameter or {ENV_MODEL}"))
            })?,
        };
        let runtime =
            p.runtime.as_ref().filter(|r| !r.trim().is_empty()).map(PathBuf::from).unwrap_or_else(default_runtime);
        Ok(Self {
            model,
            runtime,
            tile: p.tile,
            overlap: p.overlap,
            normalization: p.normalization,
            layout: p.layout,
            output: p.output,
            stretch: p.stretch,
        })
    }

    fn session(&self) -> Result<Session> {
        if !self.model.is_file() {
            return Err(PostError::InvalidInput(format!("model file `{}` not found", self.model.display())));
        }
        ensure_runtime(&self.runtime)?;
        let builder = Session::builder().map_err(onnx_err)?;
        #[cfg(windows)]
        let builder = builder
            .with_execution_providers([ort::ep::DirectML::default().build(), ort::ep::CPU::default().build()])
            .map_err(onnx_err)?;
        #[cfg(not(windows))]
        let builder = builder.with_execution_providers([ort::ep::CPU::default().build()]).map_err(onnx_err)?;
        let mut builder = builder;
        builder.commit_from_file(&self.model).map_err(onnx_err)
    }

    /// Resolve tile size, channels and layout from the model's declared input.
    fn spec(&self, session: &Session) -> Result<ModelSpec> {
        let input = session.inputs().first().ok_or_else(|| PostError::InvalidInput("model has no inputs".into()))?;
        let shape: Vec<i64> = input.dtype().tensor_shape().map(|s| s.to_vec()).unwrap_or_default();
        if shape.len() != 4 {
            return Err(PostError::InvalidInput(format!(
                "model input `{}` has shape {shape:?}; need rank 4",
                input.name()
            )));
        }
        let is_c = |d: i64| d == 1 || d == 3;
        let layout = match self.layout {
            Layout::Auto => {
                if is_c(shape[3]) && !is_c(shape[1]) {
                    Layout::Nhwc
                } else {
                    Layout::Nchw
                }
            }
            l => l,
        };
        let (c, hh, ww) = match layout {
            Layout::Nhwc => (shape[3], shape[1], shape[2]),
            _ => (shape[1], shape[2], shape[3]),
        };
        let channels = if c > 0 { c as usize } else { 3 };
        let tile = match (hh, ww) {
            (a, b) if a > 0 && b > 0 && a == b => a as usize,
            (a, b) if a > 0 && b > 0 => {
                return Err(PostError::InvalidInput(format!("non-square model input {a}x{b} is not supported")));
            }
            _ => self.tile,
        };
        if 2 * self.overlap >= tile {
            return Err(invalid(
                "stars.remove@1",
                format!("overlap {} too large for the model's {tile} px tiles", self.overlap),
            ));
        }
        Ok(ModelSpec { tile, channels, layout, normalization: self.normalization, output: self.output })
    }
}

impl StarRemover for OnnxRemover {
    fn name(&self) -> &'static str {
        "onnx"
    }

    fn remove(&self, img: &Image, progress: Progress<'_>, cancel: &AtomicBool) -> Result<Image> {
        // ort panics (rather than erroring) when the loaded library is too old for its API
        // level; keep that from taking the process down.
        catch_unwind(AssertUnwindSafe(|| {
            let mut session = self.session()?;
            let spec = self.spec(&session)?;
            run_model(
                img,
                &spec,
                self.overlap,
                self.stretch,
                |t, shape| {
                    let tensor = Tensor::from_array((shape.map(|d| d as i64), t.to_vec())).map_err(onnx_err)?;
                    let outputs = session.run(ort::inputs![tensor]).map_err(onnx_err)?;
                    if outputs.len() == 0 {
                        return Err(PostError::Numerical("model produced no output".into()));
                    }
                    let (_, data) = outputs[0].try_extract_tensor::<f32>().map_err(onnx_err)?;
                    Ok(data.to_vec())
                },
                progress,
                cancel,
            )
        }))
        .unwrap_or_else(|p| {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            Err(PostError::Numerical(format!("ONNX Runtime failed: {msg}")))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_model_and_runtime_are_errors() {
        let p = StarRemoveParams {
            backend: super::super::Backend::Onnx,
            model: Some("definitely-missing.onnx".into()),
            runtime: Some("definitely-missing-onnxruntime.dll".into()),
            ..Default::default()
        };
        let r = OnnxRemover::from_params(&p).unwrap();
        let img = Image::new(64, 64, 3);
        let e = r.remove(&img, &|_| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(e.to_string().contains("not found"), "{e}");
    }

    // ---- a hand-encoded ONNX model (protobuf), so no model file needs to be downloaded.

    fn varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                break;
            }
            out.push(b | 0x80);
        }
    }

    fn field_varint(out: &mut Vec<u8>, field: u64, v: u64) {
        varint(out, field << 3);
        varint(out, v);
    }

    fn field_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
        varint(out, (field << 3) | 2);
        varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    /// ValueInfoProto for a float tensor of the given shape (`0` = dynamic, named dim).
    fn value_info(name: &str, shape: &[u64]) -> Vec<u8> {
        let mut dims = Vec::new();
        for &d in shape {
            let mut dim = Vec::new();
            if d > 0 {
                field_varint(&mut dim, 1, d);
            } else {
                field_bytes(&mut dim, 2, b"n");
            }
            field_bytes(&mut dims, 1, &dim);
        }
        let mut tensor = Vec::new();
        field_varint(&mut tensor, 1, 1); // FLOAT
        field_bytes(&mut tensor, 2, &dims);
        let mut ty = Vec::new();
        field_bytes(&mut ty, 1, &tensor);
        let mut vi = Vec::new();
        field_bytes(&mut vi, 1, name.as_bytes());
        field_bytes(&mut vi, 2, &ty);
        vi
    }

    /// `y = sqrt(x)` with input/output `shape`.
    pub(crate) fn sqrt_model(shape: &[u64]) -> Vec<u8> {
        let mut node = Vec::new();
        field_bytes(&mut node, 1, b"x");
        field_bytes(&mut node, 2, b"y");
        field_bytes(&mut node, 4, b"Sqrt");
        let mut graph = Vec::new();
        field_bytes(&mut graph, 1, &node);
        field_bytes(&mut graph, 2, b"g");
        field_bytes(&mut graph, 11, &value_info("x", shape));
        field_bytes(&mut graph, 12, &value_info("y", shape));
        let mut opset = Vec::new();
        field_bytes(&mut opset, 1, b"");
        field_varint(&mut opset, 2, 13);
        let mut model = Vec::new();
        field_varint(&mut model, 1, 7); // IR version
        field_bytes(&mut model, 7, &graph);
        field_bytes(&mut model, 8, &opset);
        model
    }

    /// End-to-end through a real ONNX Runtime: needs `ASTRO_ONNXRUNTIME` (e.g.
    /// `C:\Windows\System32\onnxruntime.dll` on recent Windows), so it is ignored by default.
    /// Run with `cargo test -p astro-post --features onnx -- --ignored onnx_runtime`.
    #[test]
    #[ignore]
    fn onnx_runtime_end_to_end() {
        let dir = std::env::temp_dir().join(format!("astro-post-onnx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, shape, layout) in
            [("nhwc.onnx", vec![1u64, 64, 64, 3], Layout::Nhwc), ("nchw-dyn.onnx", vec![1u64, 3, 0, 0], Layout::Nchw)]
        {
            let path = dir.join(name);
            std::fs::write(&path, sqrt_model(&shape)).unwrap();
            let p = StarRemoveParams {
                backend: super::super::Backend::Onnx,
                model: Some(path.to_string_lossy().into_owned()),
                stretch: StretchMode::Never,
                tile: 48,
                overlap: 8,
                ..Default::default()
            };
            let r = OnnxRemover::from_params(&p).unwrap();
            let s = r.session().unwrap();
            let spec = r.spec(&s).unwrap();
            assert_eq!(spec.layout, layout);
            assert_eq!(spec.tile, if shape[2] > 0 { 64 } else { 48 });
            let (w, h) = (150, 100);
            let data: Vec<f32> = (0..w * h * 3).map(|i| (i % 97) as f32 / 100.0).collect();
            let img = Image::from_planar(w, h, 3, data).unwrap();
            let out = r.remove(&img, &|_| {}, &AtomicBool::new(false)).unwrap();
            for (a, b) in out.data().iter().zip(img.data()) {
                assert!((a - b.sqrt()).abs() < 1e-5, "{name}: {a} vs sqrt({b})");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
