//! File-system helpers: atomic writes, collision-free placement, directory walks.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ImportMode;
use crate::error::{LibraryError, Result, io_err};

/// A temporary sibling name for `path`, hidden (leading dot) and unique within this process.
fn temp_sibling(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{}-{n}.partial", std::process::id()))
}

/// Write `bytes` to a temporary sibling and rename it over `path`, so readers never see a
/// partial file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io_err(dir))?;
    }
    let tmp = temp_sibling(path);
    std::fs::write(&tmp, bytes).map_err(io_err(&tmp))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_err(path)(e)
    })
}

/// True for names that ingest and reindex ignore (`.hidden`, our own `.partial` files).
pub fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// Candidate file names for `name` in a folder: the name itself, then `<stem>_<hash prefix>.<ext>`
/// with growing prefixes.
fn candidate_names(name: &str, hash: &str) -> Vec<String> {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut v = vec![name.to_owned()];
    for len in [8, 16, hash.len()] {
        let len = len.min(hash.len());
        let candidate = format!("{stem}_{}{ext}", &hash[..len]);
        if !v.contains(&candidate) {
            v.push(candidate);
        }
    }
    v
}

/// Reserve `path` by creating it empty; `Ok(false)` when it already exists.
fn reserve(path: &Path) -> Result<bool> {
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(io_err(path)(e)),
    }
}

/// Copy `src` over the reserved placeholder `dest`; remove the placeholder on failure.
fn copy_into(src: &Path, dest: &Path) -> Result<()> {
    std::fs::copy(src, dest).map(drop).map_err(|e| {
        let _ = std::fs::remove_file(dest);
        io_err(src)(e)
    })
}

/// Place `src` into `dir` under `name` (or a hash-suffixed variant when the name is taken),
/// using `mode`. Returns the final path. Safe against concurrent placements into the same
/// folder: names are claimed atomically (hard link or exclusive create).
pub fn place_file(src: &Path, dir: &Path, name: &str, hash: &str, mode: ImportMode) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut try_link = mode == ImportMode::HardLinkOrCopy;
    for candidate in candidate_names(name, hash) {
        let dest = dir.join(&candidate);
        if try_link {
            match std::fs::hard_link(src, &dest) {
                Ok(()) => return Ok(dest),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                // Different volume, or links unsupported: copy this and every later file.
                Err(_) => try_link = false,
            }
        }
        if !reserve(&dest)? {
            continue;
        }
        if mode == ImportMode::Move {
            if std::fs::rename(src, &dest).is_ok() {
                return Ok(dest);
            }
            // Across volumes: copy, then delete the original only once the copy is complete.
            copy_into(src, &dest)?;
            std::fs::remove_file(src).map_err(io_err(src))?;
        } else {
            copy_into(src, &dest)?;
        }
        return Ok(dest);
    }
    Err(LibraryError::Invalid(format!("no free file name for {name} in {}", dir.display())))
}

/// Undo [`place_file`] after a later step failed.
pub fn unplace_file(src: &Path, placed: &Path, mode: ImportMode) {
    if mode == ImportMode::Move && !src.exists() {
        if std::fs::rename(placed, src).is_err() && std::fs::copy(placed, src).is_ok() {
            let _ = std::fs::remove_file(placed);
        }
    } else {
        let _ = std::fs::remove_file(placed);
    }
}

/// Every non-hidden file below `dir` (recursive), skipping hidden folders and any folder for
/// which `skip_dir` returns true. Symbolic links to folders are not followed. Sorted.
pub fn walk_files(dir: &Path, skip_dir: &dyn Fn(&Path) -> bool) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if skip_dir(&d) {
            continue;
        }
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound && d != dir => continue,
            Err(e) => return Err(io_err(&d)(e)),
        };
        for entry in entries {
            let entry = entry.map_err(io_err(&d))?;
            if is_hidden(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let ty = entry.file_type().map_err(io_err(&entry.path()))?;
            if ty.is_dir() {
                stack.push(entry.path());
            } else if ty.is_file() {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// `path` relative to `root` with `/` separators, as stored in the index.
pub fn to_rel(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str()?.to_owned()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Inverse of [`to_rel`].
pub fn from_rel(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(root.to_path_buf(), |p, part| p.join(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_add_hash_suffix() {
        let c = candidate_names("DSC_0001.NEF", "abcdef0123456789abcdef");
        assert_eq!(c[0], "DSC_0001.NEF");
        assert_eq!(c[1], "DSC_0001_abcdef01.NEF");
        assert_eq!(c[2], "DSC_0001_abcdef0123456789.NEF");
        assert_eq!(c.len(), 4);
        assert_eq!(candidate_names("noext", "ab")[1], "noext_ab");
    }

    #[test]
    fn rel_round_trip() {
        let root = Path::new("lib");
        let p = root.join("targets").join("m42").join("a.fits");
        let rel = to_rel(root, &p).unwrap();
        assert_eq!(rel, "targets/m42/a.fits");
        assert_eq!(from_rel(root, &rel), p);
        assert_eq!(to_rel(root, Path::new("elsewhere/a.fits")), None);
    }

    #[test]
    fn placement_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.fits");
        let b = dir.path().join("b.fits");
        std::fs::write(&a, b"first").unwrap();
        std::fs::write(&b, b"second").unwrap();
        let dest = dir.path().join("dest");
        for mode in [ImportMode::Copy, ImportMode::HardLinkOrCopy] {
            let d = tempfile::tempdir_in(dir.path()).unwrap();
            let p1 = place_file(&a, d.path(), "x.fits", "1111111111111111", mode).unwrap();
            let p2 = place_file(&b, d.path(), "x.fits", "2222222222222222", mode).unwrap();
            assert_eq!(p1.file_name().unwrap(), "x.fits");
            assert_eq!(p2.file_name().unwrap(), "x_22222222.fits");
            assert_eq!(std::fs::read(&p1).unwrap(), b"first");
            assert_eq!(std::fs::read(&p2).unwrap(), b"second");
        }
        let moved = place_file(&a, &dest, "a.fits", "33", ImportMode::Move).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&moved).unwrap(), b"first");
        unplace_file(&a, &moved, ImportMode::Move);
        assert!(a.exists() && !moved.exists());
    }

    #[test]
    fn atomic_write_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub").join("f.json");
        write_atomic(&p, b"{}").unwrap();
        write_atomic(&p, b"{\"a\":1}").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"{\"a\":1}");
        assert_eq!(std::fs::read_dir(p.parent().unwrap()).unwrap().count(), 1);
    }
}
