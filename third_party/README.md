# Third-party sources

## LibRaw 0.21.1 (`third_party/LibRaw`)

- Upstream: https://www.libraw.org/ — copied unmodified from the `libraw_rs_vendor` 1.0.0 crate
  (`libraw/`, `internal/`, `src/`, license files, README, changelog). Samples, build files and docs were omitted.
- License: LibRaw is dual-licensed **LGPL-2.1 or CDDL-1.0**. astro-app uses it under the
  **CDDL-1.0** terms, which allow static linking into a differently licensed program as long as
  the LibRaw source files (including any changes to them) stay available under CDDL. They are,
  here, unmodified. See `LibRaw/LICENSE.CDDL` and `LibRaw/COPYRIGHT`.
- Built by `crates/astro-raw/build.rs` with the `cc` crate (no CMake). The `*_ph.cpp` files are
  placeholders that upstream's own makefiles skip; we skip them too.
- Our only interface to it is the flat C shim in `crates/astro-raw/shim/astro_raw_shim.cpp`, so
  no Rust code depends on LibRaw's struct layouts.

## Nikon SDK (not here)

The Nikon SDK is proprietary and may not be redistributed. It is never committed. From M3 on,
`nikon-bridge` loads it from a folder you choose at install time.
