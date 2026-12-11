#!/usr/bin/env python3
"""Dataset manifests for regression tests (standard library only, Python 3.11+).

Raw test data never goes into git. A manifest (TOML) lists each file with its size and
SHA-256, plus an optional download URL. Data lives under datasets/data/<name>/.

    python scripts/datasets.py hash  D:/Astro/2026-11-12 --name d5600-m42 > datasets/manifests/d5600-m42.toml
    python scripts/datasets.py fetch datasets/manifests/d5600-m42.toml      # downloads files that have a url
    python scripts/datasets.py verify datasets/manifests/d5600-m42.toml     # checks sizes and hashes

`hash` writes paths relative to the folder you give it; copy (or symlink) that folder to
datasets/data/<name>/ so `verify` and the tests can find it, or pass --root.
"""

from __future__ import annotations

import argparse
import hashlib
import shutil
import sys
import tomllib
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DATA = REPO / "datasets" / "data"
SCHEMA = "astro-app/dataset@1"
KINDS = {"light", "dark", "flat", "bias", "darkflat"}
DATA_EXTENSIONS = {".nef", ".cr2", ".cr3", ".arw", ".dng", ".fits", ".fit", ".fts", ".xisf", ".ser"}


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def load(manifest: Path) -> dict:
    with manifest.open("rb") as f:
        m = tomllib.load(f)
    if m.get("schema") != SCHEMA:
        sys.exit(f"{manifest}: expected schema = \"{SCHEMA}\"")
    for key in ("name", "files"):
        if key not in m:
            sys.exit(f"{manifest}: missing '{key}'")
    return m


def root_for(m: dict, root: str | None) -> Path:
    return Path(root) if root else DATA / m["name"]


def guess_kind(rel: Path) -> str | None:
    for part in (p.lower() for p in rel.parts[:-1]):
        for kind in ("darkflat", "light", "dark", "flat", "bias"):
            if part.rstrip("s") == kind or part == kind:
                return kind
    return None


def toml_str(s: str) -> str:
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def cmd_hash(args: argparse.Namespace) -> int:
    folder = Path(args.folder)
    files = sorted(p for p in folder.rglob("*") if p.is_file() and p.suffix.lower() in DATA_EXTENSIONS)
    if not files:
        print(f"no image files under {folder}", file=sys.stderr)
        return 1
    out = [
        f"schema = {toml_str(SCHEMA)}",
        f"name = {toml_str(args.name)}",
        f"description = {toml_str(args.description or '')}",
        f"license = {toml_str(args.license)}",
        "",
    ]
    for p in files:
        rel = p.relative_to(folder)
        out.append("[[files]]")
        out.append(f"path = {toml_str(rel.as_posix())}")
        out.append(f"size = {p.stat().st_size}")
        out.append(f"sha256 = {toml_str(sha256(p))}")
        if kind := guess_kind(rel):
            out.append(f"kind = {toml_str(kind)}")
        out.append("")
        print(f"hashed {rel}", file=sys.stderr)
    print("\n".join(out))
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    m = load(Path(args.manifest))
    root = root_for(m, args.root)
    bad = 0
    for f in m["files"]:
        p = root / f["path"]
        if not p.is_file():
            print(f"MISSING  {f['path']}")
            bad += 1
        elif p.stat().st_size != f["size"]:
            print(f"SIZE     {f['path']} ({p.stat().st_size} != {f['size']})")
            bad += 1
        elif sha256(p) != f["sha256"]:
            print(f"HASH     {f['path']}")
            bad += 1
        elif f.get("kind") and f["kind"] not in KINDS:
            print(f"KIND     {f['path']}: unknown kind {f['kind']!r}")
            bad += 1
    print(f"{len(m['files']) - bad}/{len(m['files'])} files OK in {root}")
    return 1 if bad else 0


def cmd_fetch(args: argparse.Namespace) -> int:
    m = load(Path(args.manifest))
    root = root_for(m, args.root)
    missing_url = 0
    for f in m["files"]:
        dest = root / f["path"]
        if dest.is_file() and dest.stat().st_size == f["size"] and sha256(dest) == f["sha256"]:
            continue
        url = f.get("url")
        if not url:
            missing_url += 1
            continue
        dest.parent.mkdir(parents=True, exist_ok=True)
        tmp = dest.with_suffix(dest.suffix + ".part")
        print(f"downloading {f['path']}")
        with urllib.request.urlopen(url) as r, tmp.open("wb") as out:
            shutil.copyfileobj(r, out)
        if sha256(tmp) != f["sha256"]:
            tmp.unlink()
            print(f"checksum mismatch for {f['path']}; discarded", file=sys.stderr)
            return 1
        tmp.replace(dest)
    if missing_url:
        print(f"{missing_url} file(s) have no url: copy them into {root} yourself")
    return cmd_verify(args)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    h = sub.add_parser("hash", help="write a manifest for a folder of frames to stdout")
    h.add_argument("folder")
    h.add_argument("--name", required=True)
    h.add_argument("--description")
    h.add_argument("--license", default="private (own data, not redistributable)")
    h.set_defaults(func=cmd_hash)
    for name, func in (("verify", cmd_verify), ("fetch", cmd_fetch)):
        p = sub.add_parser(name)
        p.add_argument("manifest")
        p.add_argument("--root", help="data folder (default datasets/data/<name>)")
        p.set_defaults(func=func)
    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
