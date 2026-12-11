//! Render jobs: evaluate a post-processing recipe (`astro-app/recipe@1`) on files and write
//! the output image. Inputs are referenced by name from the recipe's `inputs` table.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::Header;
use astro_io::{Compression, SampleFormat, WriteOptions};

use crate::{PipelineError, Progress, Result, Stage};

/// Load the inputs, run the recipe and write its output. The format follows the extension:
/// FITS/XISF as 32-bit float, or a display export (JPEG, 16-bit PNG/TIFF).
pub fn run(
    recipe: &serde_json::Value,
    inputs: &BTreeMap<String, PathBuf>,
    output: &Path,
    progress: &(dyn Fn(Progress) + Sync),
    cancel: &AtomicBool,
) -> Result<serde_json::Value> {
    let recipe: astro_post::Recipe =
        serde_json::from_value(recipe.clone()).map_err(|e| PipelineError::Invalid(format!("recipe: {e}")))?;
    let mut images = HashMap::new();
    let mut header = Header::new();
    for (i, (name, path)) in inputs.iter().enumerate() {
        progress(Progress {
            stage: Stage::Masters,
            fraction: 0.1 * i as f64 / inputs.len().max(1) as f64,
            message: format!("loading {name}"),
        });
        let f = astro_io::read(path).map_err(|e| PipelineError::Read(path.display().to_string(), e))?;
        if header.cards().is_empty() {
            header = f.header.clone();
        }
        images.insert(name.clone(), f.image);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(PipelineError::Cancelled);
    }
    progress(Progress { stage: Stage::Integrate, fraction: 0.1, message: "processing".into() });
    let outputs = astro_post::run_recipe(&recipe, &images).map_err(|e| PipelineError::Invalid(e.to_string()))?;
    let image = outputs
        .get(&recipe.output)
        .ok_or_else(|| PipelineError::Invalid(format!("recipe produced no '{}'", recipe.output)))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(PipelineError::Cancelled);
    }
    progress(Progress { stage: Stage::Write, fraction: 0.95, message: "writing".into() });
    header.add_history(&format!("astro-app {} recipe render", env!("CARGO_PKG_VERSION")));
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::io_err(parent, e))?;
    }
    if astro_io::export::is_export_format(output) {
        // Display exports expect a stretched image; 16-bit keeps gradients smooth.
        astro_io::export::export(output, image, astro_io::export::ExportDepth::U16, 95)
            .map_err(|e| crate::io_err(output, e))?;
    } else {
        let opts = WriteOptions { format: SampleFormat::F32, compression: Compression::Lz4 };
        astro_io::write(output, image, &header, &opts).map_err(|e| crate::io_err(output, e))?;
    }
    progress(Progress { stage: Stage::Write, fraction: 1.0, message: "done".into() });
    Ok(serde_json::json!({
        "output": output,
        "width": image.width(),
        "height": image.height(),
        "channels": image.channels(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::Image;

    #[test]
    fn renders_recipe_to_xisf_and_png() {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (64, 48);
        let data: Vec<f32> = (0..3 * w * h).map(|i| 0.01 + 0.02 * ((i % w) as f32 / w as f32)).collect();
        let img = Image::from_planar(w, h, 3, data).unwrap();
        let input = dir.path().join("stack.xisf");
        let opts = WriteOptions { format: SampleFormat::F32, compression: Compression::None };
        astro_io::write(&input, &img, &Header::new(), &opts).unwrap();
        let recipe = serde_json::json!({
            "schema": "astro-app/recipe@1",
            "inputs": { "stack": "stack.xisf" },
            "nodes": [
                { "id": "bg", "op": "background.poly@1", "in": ["stack"], "params": { "degree": 1 } },
                { "id": "s", "op": "stretch.autostf@1", "in": ["bg"], "params": {} }
            ],
            "output": "s"
        });
        let inputs = BTreeMap::from([("stack".to_string(), input)]);
        for name in ["out.xisf", "out.png"] {
            let out = dir.path().join(name);
            let r = run(&recipe, &inputs, &out, &|_| {}, &AtomicBool::new(false)).unwrap();
            assert_eq!(r["width"], 64);
            assert!(out.is_file());
        }
        let back = astro_io::read(dir.path().join("out.xisf")).unwrap();
        assert_eq!(back.image.channels(), 3);
        let bad = serde_json::json!({ "schema": "astro-app/recipe@1", "nodes": [], "output": "nope" });
        assert!(run(&bad, &inputs, &dir.path().join("x.xisf"), &|_| {}, &AtomicBool::new(false)).is_err());
    }
}
