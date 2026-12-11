//! `astro sync pull` and `astro archive`: move nights from the field laptop to the desktop, and
//! raw frames to an archive once a target is stacked.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum SyncCommand {
    /// Pull new files from another astrod's library (e.g. the field laptop) into a local library.
    Pull(PullArgs),
}

#[derive(Args)]
pub struct PullArgs {
    /// The laptop's address, e.g. http://192.168.1.20:7600
    url: String,
    /// Local library folder.
    #[arg(long, default_value = "astro-data/library")]
    library: PathBuf,
    /// Device token from pairing this machine with the laptop (or env ASTRO_TOKEN).
    #[arg(long, env = "ASTRO_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// SHA-256 fingerprint of the laptop's HTTPS server certificate (printed by astrod --tls).
    #[arg(long)]
    pin: Option<String>,
    /// Only nights since this date (YYYY-MM-DD).
    #[arg(long)]
    since: Option<String>,
    /// Only this target (name or slug).
    #[arg(long)]
    target: Option<String>,
    /// With --target: include calibration frames and masters too.
    #[arg(long)]
    calibration: bool,
    /// Take review status and notes from the laptop even when edited here.
    #[arg(long)]
    overwrite_metadata: bool,
    /// Only list what would be downloaded.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand)]
pub enum ArchiveCommand {
    /// Move a target's raw lights to an archive folder (previews, sidecars and index stay).
    Target(ArchiveArgs),
    /// Move a target's archived lights back into the library.
    Restore(RestoreArgs),
}

#[derive(Args)]
pub struct ArchiveArgs {
    /// Target name or slug.
    target: String,
    /// Archive folder (any path or SMB share), outside the library.
    archive: PathBuf,
    #[arg(long, default_value = "astro-data/library")]
    library: PathBuf,
    /// Copy instead of move.
    #[arg(long)]
    copy: bool,
}

#[derive(Args)]
pub struct RestoreArgs {
    target: String,
    #[arg(long, default_value = "astro-data/library")]
    library: PathBuf,
}

fn api_base(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.ends_with("/api/v1") { u.to_owned() } else { format!("{u}/api/v1") }
}

fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 { format!("{:.2} GB", b / 1e9) } else { format!("{:.1} MB", b / 1e6) }
}

pub fn pull(a: PullArgs) -> Result<()> {
    let lib = astro_library::Library::open(&a.library).with_context(|| format!("opening {}", a.library.display()))?;
    let base = api_base(&a.url);
    let opts =
        astro_sync::PullOptions { token: a.token, pinned_cert_sha256: a.pin, overwrite_metadata: a.overwrite_metadata };
    let filter = astro_sync::ManifestFilter { since: a.since, target: a.target, calibration: a.calibration };
    if a.dry_run {
        let m = astro_sync::fetch_manifest(&base, &opts, &filter)?;
        let bytes: u64 = m.files.iter().map(|f| f.size).sum();
        println!("{} files, {} listed by {}", m.files.len(), human(bytes), a.url);
        return Ok(());
    }
    let cancel = AtomicBool::new(false);
    let progress = |p: astro_sync::PullProgress| {
        eprint!("\r{}/{} files, {} / {}   ", p.files_done, p.files_total, human(p.bytes_done), human(p.bytes_total));
    };
    let r = astro_sync::pull(&base, &opts, &lib, &filter, &progress, &cancel)?;
    eprintln!();
    println!(
        "{} listed: {} downloaded ({} resumed, {}), {} already here, {} indexed",
        r.listed,
        r.downloaded,
        r.resumed,
        human(r.bytes),
        r.present + r.present_elsewhere,
        r.indexed
    );
    for (path, err) in &r.failed {
        eprintln!("failed: {path}: {err}");
    }
    if !r.failed.is_empty() {
        bail!("{} files failed; run the same command again to retry", r.failed.len());
    }
    Ok(())
}

fn find_target(lib: &astro_library::Library, name: &str) -> Result<astro_library::Target> {
    let wanted = name.trim().to_lowercase();
    lib.targets()?
        .into_iter()
        .find(|t| t.slug == wanted || t.name.to_lowercase() == wanted)
        .with_context(|| format!("no target {name:?} in the library"))
}

fn report(r: &astro_library::ArchiveReport) -> Result<()> {
    println!("{} moved ({}), {} unchanged", r.moved, human(r.bytes), r.unchanged);
    for (path, err) in &r.failed {
        eprintln!("failed: {path}: {err}");
    }
    if !r.failed.is_empty() {
        bail!("{} frames failed (nothing was lost; fix and run again)", r.failed.len());
    }
    Ok(())
}

pub fn archive(cmd: ArchiveCommand) -> Result<()> {
    let cancel = AtomicBool::new(false);
    let progress = |p: astro_library::ArchiveProgress| eprint!("\r{}/{}   ", p.done, p.total);
    match cmd {
        ArchiveCommand::Target(a) => {
            let lib = astro_library::Library::open(&a.library)?;
            let t = find_target(&lib, &a.target)?;
            let mode = if a.copy { astro_library::ArchiveMode::Copy } else { astro_library::ArchiveMode::Move };
            let r = lib.archive_target_raws(t.id, &a.archive, mode, &progress, &cancel)?;
            eprintln!();
            report(&r)
        }
        ArchiveCommand::Restore(a) => {
            let lib = astro_library::Library::open(&a.library)?;
            let t = find_target(&lib, &a.target)?;
            let r = lib.restore_target_raws(t.id, &progress, &cancel)?;
            eprintln!();
            report(&r)
        }
    }
}
