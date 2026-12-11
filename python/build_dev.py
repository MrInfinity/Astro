"""Build the astro_app native extension with cargo and copy it into the package.

Usage (from anywhere):

    py -X utf8 python/build_dev.py [--debug] [--features pipeline]

Only the standard library is used. The extension is built for the stable ABI
(abi3, CPython >= 3.9), so one build works with any of those interpreters.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
MANIFEST = ROOT / "crates" / "astro-py" / "Cargo.toml"
PACKAGE = HERE / "astro_app"


def find_cargo() -> str:
    cargo = shutil.which("cargo")
    if cargo:
        return cargo
    home_cargo = Path.home() / ".cargo" / "bin" / ("cargo.exe" if os.name == "nt" else "cargo")
    if home_cargo.exists():
        return str(home_cargo)
    sys.exit("cargo not found: install Rust from https://rustup.rs or add ~/.cargo/bin to PATH")


def target_name() -> str:
    if sys.platform == "win32":
        return "_native.pyd"
    return "_native.abi3.so"


def build(release: bool, features: list[str]) -> Path:
    cmd = [find_cargo(), "build", "-p", "astro-py", "--manifest-path", str(MANIFEST), "--message-format=json-render-diagnostics"]
    if release:
        cmd.append("--release")
    if features:
        cmd += ["--features", ",".join(features)]
    env = dict(os.environ)
    # Let PyO3 inspect this interpreter instead of searching PATH for one.
    env.setdefault("PYO3_PYTHON", sys.executable)
    if sys.platform != "win32":
        # Unix extension modules must not link libpython.
        env.setdefault("PYO3_BUILD_EXTENSION_MODULE", "1")
    print("+", " ".join(cmd), flush=True)
    proc = subprocess.Popen(cmd, cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8")
    artifact: Path | None = None
    assert proc.stdout is not None
    for line in proc.stdout:
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") == "compiler-artifact" and msg.get("target", {}).get("name") == "astro_app":
            for f in msg.get("filenames", []):
                if f.endswith((".dll", ".so", ".dylib")):
                    artifact = Path(f)
    if proc.wait() != 0:
        sys.exit(f"cargo build failed with exit code {proc.returncode}")
    if artifact is None:
        sys.exit("cargo did not report the astro_app cdylib artifact")
    return artifact


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--debug", action="store_true", help="build the dev profile instead of release")
    ap.add_argument("--features", default="", help="comma-separated cargo features, e.g. 'pipeline'")
    args = ap.parse_args()
    features = [f for f in args.features.split(",") if f.strip()]
    artifact = build(not args.debug, features)
    dest = PACKAGE / target_name()
    try:
        shutil.copy2(artifact, dest)
    except PermissionError:
        sys.exit(f"cannot overwrite {dest}: is a Python process still using it?")
    print(f"copied {artifact} -> {dest}")


if __name__ == "__main__":
    main()
