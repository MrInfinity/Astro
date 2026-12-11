# astro_app (Python bindings)

Python access to the astro-app Rust core: FITS/XISF/raw I/O, robust statistics, star
detection, debayering, JPEG previews and (optionally) the full stacking pipeline.

The extension is built with [PyO3](https://pyo3.rs) for the **stable ABI (abi3, CPython ≥ 3.9)**,
so one build works with every CPython 3.9+ interpreter. It has no Python dependencies;
NumPy is optional.

## Build (development)

Needs a Rust toolchain (`rustup`). From the repository root:

```sh
py -X utf8 python/build_dev.py                       # release build, no pipeline
py -X utf8 python/build_dev.py --features pipeline   # include astro_app.stack()
py -X utf8 python/build_dev.py --debug               # faster compile, slower code
```

`build_dev.py` (standard library only) runs `cargo build -p astro-py --release` and copies
the cdylib (`target/release/astro_app.dll` on Windows) to `python/astro_app/_native.pyd`
(`_native.abi3.so` on Linux/macOS). Close any Python session that has the module loaded
before rebuilding on Windows, since the loaded `.pyd` is locked.

Then put `python/` on `sys.path` (or `PYTHONPATH`) and `import astro_app`.

### Wheels

`python/pyproject.toml` is set up for [maturin](https://www.maturin.rs) (`maturin>=1.5`,
module `astro_app._native`):

```sh
cd python
maturin build --release          # add "pipeline" to [tool.maturin] features to include stack()
```

maturin ≥ 1.9.4 sets `PYO3_BUILD_EXTENSION_MODULE` itself. The crate also has a legacy
`extension-module` cargo feature (off by default, so `cargo test -p astro-py` links normally).

## Test

```sh
py -X utf8 python/build_dev.py
py -X utf8 -m unittest discover -s python/tests -v
```

The tests use only `unittest`; the NumPy test is skipped when NumPy is absent and the
pipeline tests adapt to whether the `pipeline` feature was built.

## Use

```python
import astro_app as aa

img, header, meta = aa.read("light_0001.fits")   # FITS, XISF or camera raw
img.width, img.height, img.channels, img.shape   # shape = (channels, height, width)
meta["exposure_s"], meta["cfa"], meta["sample_format"], meta["file_format"]
aa.header_get(header, "EXPTIME")                  # header = [(key, value, comment), ...]

img.stats(0)   # {count, min, max, mean, stddev, median, mad, sigma_mad, noise}

det = aa.detect_stars(img, cfa=meta.get("cfa"), sigma=5.0, max_stars=3000)
det["quality"]["fwhm"], det["stars"][0]["x"], det["stars"][0]["hfr"]

rgb = aa.debayer(img, "RGGB", "mhc")              # or "bilinear"
open("preview.jpg", "wb").write(aa.preview_jpeg(rgb, max_dim=1600, quality=88))

aa.write("out.xisf", rgb, header, format="f32", compression="lz4")
aa.write("out.fits", rgb, {"OBJECT": "M 42"}, format="u16")
```

### Pixels without NumPy

```python
img = aa.Image(640, 480, channels=1)                  # zero-filled
img = aa.Image.from_bytes(w, h, c, data)              # little-endian float32, planar
data = img.to_bytes()
img.get(x, y, c); img.set(x, y, c, 0.5)
img = aa.image_from_list(values, w, h, c)             # struct-based helpers
values = aa.image_to_list(img)
```

### NumPy (optional)

`Image` implements `__array_interface__`, so once NumPy is installed:

```python
import numpy as np
arr = np.asarray(img)       # zero-copy float32 view, shape (channels, height, width)
arr *= 2.0                  # writes go straight into the Image
img2 = aa.Image.from_bytes(w, h, c, arr.astype("<f4").tobytes())
```

The array keeps the `Image` alive. Don't share one `Image` between threads while
writing to it through NumPy: the Rust side does not see those writes as borrows.

### Stacking (`--features pipeline`)

```python
def progress(p):            # {"stage": "calibrate", "fraction": 0.42, "message": "..."}
    print(f"{p['fraction']:5.1%} {p['stage']}: {p['message']}")

result = aa.stack({"lights": [...], "darks": [...], "output": "stack.xisf"}, progress)
result = aa.stack("plan.json")        # a path to a JSON plan, or a JSON string
```

`plan` follows `astro_pipeline::StackPlan`. The GIL is released while the pipeline runs on a
worker thread; `progress` is called on the calling thread. Ctrl+C (KeyboardInterrupt) or an
exception raised in `progress` cancels the run and is re-raised. `aa.HAS_PIPELINE` says whether
the module was built with the feature.

### Errors

* Missing or unreadable files raise `OSError` (`FileNotFoundError`, `PermissionError`), as do
  corrupt FITS/XISF/raw files.
* Bad arguments (unknown extension, sample format, compression, CFA pattern, wrong sizes)
  raise `ValueError`; wrong types raise `TypeError`; out-of-range pixels raise `IndexError`.
