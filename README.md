# astro-app

Open-source astrophotography, end to end: plan → connect gear → frame & focus → capture with
PHD2 guiding → calibrate → register → stack → post-process → export & publish. One Rust core,
a local service (`astrod`) and a web UI that works on the laptop at the scope and on a phone.

Built around a DSLR + small refractor + star-tracker rig (Nikon D5600, RedCat 51, Star Adventurer
2i Pro, SSAG + PHD2), but nothing in the core is specific to it.

**Status:** M0–M6 built and tested on simulated hardware and synthetic data, with first runs on
real D5600 NEFs and real ASTAP plate solving:
library and stacking ([M1](docs/M1.md)), processing ([M2](docs/M2.md)), capture ([M3](docs/M3.md)),
plate solving, polar alignment and planning ([M4](docs/M4.md)), phone pairing, laptop → desktop
sync, archive and gallery publishing ([M5](docs/M5.md)), planetary/lunar lucky imaging, nightscape
sky/foreground stacking and star removal ([M6](docs/M6.md)). Next: camera control through the Nikon
SDK, then M7 (plugins and drivers). See
[docs/DESIGN.md](docs/DESIGN.md) for the design and roadmap.

## Layout

| Path | What |
|---|---|
| `crates/astro-core` | Image type, FITS-style headers, frame metadata, statistics, stretch, synthetic star fields |
| `crates/astro-io` | FITS and XISF read/write, camera raw via LibRaw, JPEG previews |
| `crates/astro-raw` | Vendored LibRaw built from source behind a small C shim |
| `crates/astro-devices` | Device traits plus the simulated camera and tracker |
| `crates/astro-guide` | PHD2 client (event server protocol) and a fake PHD2 for tests |
| `crates/astro-stars` | Background mesh, star detection and frame quality |
| `crates/astro-stack` | Normalization, weighting, pixel rejection, streaming integration, drizzle |
| `crates/astro-calib` | Masters, calibration, dark optimization, cosmetic correction, debayer |
| `crates/astro-register` | Star-asterism registration and resampling |
| `crates/astro-pipeline` | Stack plans and the full stacking run |
| `crates/astro-library` | Frame library: ingest, sidecars, SQLite index, review status |
| `crates/astro-post` | Post-processing: gradient removal, stretches, noise reduction, deconvolution, masks |
| `crates/astro-sky` | Ephemerides, twilight, visibility, object catalog, exposure planner |
| `crates/astro-solve` | WCS, plate-solver adapters (ASTAP, astrometry.net), framing, polar alignment |
| `crates/astro-publish` | Web JPEGs with EXIF/XMP, annotation, acquisition card, gallery bundle, publish to folder or SFTP |
| `crates/astro-sync` | Laptop → desktop sync: content-hashed manifest, resumable verified pull |
| `crates/astro-planetary` | Planetary/lunar lucky imaging: SER video, frame ranking, multi-point alignment, stacking, wavelet sharpening |
| `crates/astro-nightscape` | Nightscapes: composition grouping, sky/foreground mask, sky registration with distortion grid, blended stacks |
| `crates/astro-capture` | Capture sequencer, live frame analysis, focus aids, alerts |
| `crates/astro-api` | HTTP + WebSocket API (`/api/v1`) and background jobs |
| `crates/astro-py` + `python/` | Python bindings |
| `bins/astrod` | The service |
| `bins/astro-worker` | Runs stacking and processing jobs in a child process |
| `bins/astro-cli` | `astro` command line: info, convert, preview, simulate, stack |
| `web/` | React + TypeScript UI |
| `datasets/`, `scripts/datasets.py` | Regression dataset manifests (data itself is never committed) |

## Build

Needs Rust 1.89+ with a C++ compiler (MSVC on Windows, gcc/clang elsewhere) and Node 22+.

```powershell
cargo build --release
cd web; npm ci; npm run build; cd ..
.\target\release\astrod.exe --sim
```

Then open http://127.0.0.1:7600. The first build compiles LibRaw and takes a couple of minutes.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
LibRaw is included under CDDL-1.0; see [third_party/README.md](third_party/README.md).
The Nikon SDK is never redistributed: you download it from Nikon yourself.
