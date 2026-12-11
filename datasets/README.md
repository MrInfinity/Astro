# Regression datasets

Raw frames are large and often not redistributable, so **no image data is committed**.
Each dataset is a manifest in `manifests/` (file list, sizes, SHA-256, optional download URL);
the data itself lives in `datasets/data/<name>/`, which git ignores.

```powershell
# Describe one of your own sessions (paths are stored relative to the folder):
py scripts/datasets.py hash D:\Astro\2026-11-12_M42 --name d5600-m42-2026-11 > datasets/manifests/d5600-m42-2026-11.toml

# Put the data where the tests look for it, then check it:
robocopy D:\Astro\2026-11-12_M42 datasets\data\d5600-m42-2026-11 /E
py scripts/datasets.py verify datasets/manifests/d5600-m42-2026-11.toml

# For manifests whose files have a `url`, download and verify:
py scripts/datasets.py fetch datasets/manifests/<name>.toml
```

Folder names are used to guess the frame type (`lights/`, `darks/`, `flats/`, `bias/`,
`darkflats/`), recorded as `kind` in the manifest.

## Manifest format (`astro-app/dataset@1`)

See [`manifests/example.toml`](manifests/example.toml).

From M1 on, each manifest can also carry an `[expect]` table with baseline quality metrics
for its stacked result (star count, median FWHM, background noise). The stacking regression
job compares new results to it within tolerances.

## Choosing public data

When adding a public dataset, record its license in the manifest and prefer sources that allow
redistribution of derived results. A sample NEF for a specific camera model is the most useful
single addition for testing raw decoding (`ASTRO_TEST_RAW=path cargo test -p astro-raw -p astro-io`).
