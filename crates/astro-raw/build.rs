//! Compiles the vendored LibRaw (third_party/LibRaw) plus our C shim into a static library.
//! No CMake or system LibRaw needed; only a C++ compiler (MSVC on Windows, gcc/clang elsewhere).

use std::path::{Path, PathBuf};

fn collect_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read LibRaw source dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "cpp") {
            // *_ph.cpp are placeholders that upstream's makefiles never build.
            let name = path.file_name().unwrap().to_string_lossy();
            if !name.ends_with("_ph.cpp") {
                out.push(path);
            }
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let libraw = manifest.join("../../third_party/LibRaw");
    let shim = manifest.join("shim/astro_raw_shim.cpp");

    let mut sources = Vec::new();
    collect_sources(&libraw.join("src"), &mut sources);
    sources.sort();
    assert!(sources.len() > 50, "LibRaw sources missing under {}", libraw.display());

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .include(&libraw)
        .files(&sources)
        .file(&shim)
        .define("LIBRAW_NODLL", None)
        .warnings(false)
        .extra_warnings(false)
        // LibRaw is slow unoptimized and we never debug into it.
        .opt_level(2);
    if target_os == "windows" {
        build
            .define("WIN32", None)
            .define("_CRT_SECURE_NO_WARNINGS", None)
            .flag_if_supported("/EHsc")
            .flag_if_supported("/bigobj")
            .flag_if_supported("/W0");
    } else {
        build.flag_if_supported("-w");
    }
    build.compile("astro_libraw");

    if target_os == "windows" {
        println!("cargo:rustc-link-lib=ws2_32");
    }
    println!("cargo:rerun-if-changed={}", shim.display());
    println!("cargo:rerun-if-changed={}", libraw.join("src").display());
    println!("cargo:rerun-if-changed={}", libraw.join("libraw").display());
}
