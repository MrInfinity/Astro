//! Publishing a bundle to a gallery root: a local / SMB directory or an SFTP server (via the
//! system OpenSSH `sftp` client in batch mode, key authentication only), then merging the
//! gallery `index.json`, writing `index.html` when missing, and an optional webhook.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bundle::{GalleryImage, read_bundle};
use crate::gallery::{GalleryEntry, INDEX_HTML, merge_index};
use crate::{PublishError, Result};

/// Where a gallery lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Destination {
    /// A directory served as-is (local disk or an SMB UNC path such as `\\nas\www\gallery`).
    LocalDir {
        /// Gallery root.
        path: PathBuf,
    },
    /// A remote directory reached with OpenSSH `sftp -b` using key authentication
    /// (`BatchMode=yes`: no password prompts; the host key must already be in `known_hosts`).
    Sftp {
        /// Host name or address.
        host: String,
        /// SSH port.
        #[serde(default = "default_port")]
        port: u16,
        /// Remote user.
        user: String,
        /// Gallery root on the server (absolute, or relative to the login directory).
        remote_dir: String,
        /// Private key file; the agent / ssh config is used when absent.
        #[serde(default)]
        identity_file: Option<PathBuf>,
    },
}

fn default_port() -> u16 {
    22
}

/// Options for [`publish`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PublishOptions {
    /// Title for a newly created gallery.
    pub gallery_title: String,
    /// Public URL of the gallery root (`https://example.org/astro`), used for the webhook and
    /// the report.
    pub public_base_url: Option<String>,
    /// Webhook URL to POST `{slug, title, url?}` to after publishing.
    pub webhook_url: Option<String>,
    /// Write `index.html` into the gallery root when it has none.
    pub write_index_html: bool,
    /// The `sftp` executable.
    pub sftp_program: PathBuf,
}

impl Default for PublishOptions {
    fn default() -> Self {
        Self {
            gallery_title: "Astrophotography".into(),
            public_base_url: None,
            webhook_url: None,
            write_index_html: true,
            sftp_program: PathBuf::from("sftp"),
        }
    }
}

/// Publishing phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishStage {
    /// Reading the bundle and (for SFTP) fetching the remote index.
    Prepare,
    /// Copying / uploading files.
    Upload,
    /// Writing the gallery index.
    Index,
    /// Calling the webhook.
    Webhook,
    /// Finished.
    Done,
}

/// A progress report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishProgress {
    /// Current phase.
    pub stage: PublishStage,
    /// Files done in this phase.
    pub done: usize,
    /// Files in this phase.
    pub total: usize,
    /// Human-readable status.
    pub message: String,
}

/// Outcome of [`publish`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublishReport {
    /// Published slug.
    pub slug: String,
    /// Public URL of the image in the gallery viewer (`<base>/#<slug>`), when
    /// `public_base_url` is set.
    pub url: Option<String>,
    /// Public URL of the bundle directory (`<base>/<slug>/`), when `public_base_url` is set.
    #[serde(default)]
    pub bundle_url: Option<String>,
    /// Number of files transferred (bundle files plus `image.json`).
    pub files: usize,
    /// Entries in the gallery index after merging.
    pub gallery_entries: usize,
    /// Whether `index.html` was written.
    pub wrote_index_html: bool,
    /// Webhook failure (publishing itself succeeded).
    pub webhook_error: Option<String>,
}

/// Sends a webhook: `(url, json payload)`.
pub type WebhookSender<'a> = &'a dyn Fn(&str, &Value) -> std::result::Result<(), String>;

/// POST JSON with the system `curl` (shipped with Windows 10+ and most Linux distributions).
pub fn curl_webhook(url: &str, payload: &Value) -> std::result::Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("webhook URL must be http(s): {url}"));
    }
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "-f",
            "-m",
            "20",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            "@-",
            "--",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload.to_string().as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// The webhook payload.
pub fn webhook_payload(img: &GalleryImage, url: Option<&str>) -> Value {
    let mut v = json!({ "slug": img.slug, "title": img.title });
    if let Some(u) = url {
        v["url"] = Value::String(u.into());
    }
    v
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(PublishError::Cancelled) } else { Ok(()) }
}

fn now() -> String {
    jiff::Timestamp::now().to_string()
}

/// Files to transfer: every bundle file, then `image.json`.
fn bundle_file_names(img: &GalleryImage) -> Vec<String> {
    let mut v: Vec<String> = img.files.iter().map(|f| f.name.clone()).collect();
    v.push("image.json".into());
    v
}

/// Publish the bundle in `bundle_dir` (a directory produced by
/// [`build_bundle`](crate::bundle::build_bundle)) to `dest`.
///
/// Bundle files are transferred first and the gallery `index.json` last, so the index never
/// references missing files. `cancel` is checked between files (local) or polled while
/// `sftp` runs (the process is killed on cancel).
pub fn publish(
    bundle_dir: &Path,
    dest: &Destination,
    opts: &PublishOptions,
    webhook: Option<WebhookSender<'_>>,
    progress: &mut dyn FnMut(&PublishProgress),
    cancel: &AtomicBool,
) -> Result<PublishReport> {
    let report = |progress: &mut dyn FnMut(&PublishProgress), stage, done, total, message: String| {
        progress(&PublishProgress { stage, done, total, message });
    };
    report(progress, PublishStage::Prepare, 0, 1, format!("reading {}", bundle_dir.display()));
    let img = read_bundle(bundle_dir)?;
    for name in bundle_file_names(&img) {
        let p = bundle_dir.join(&name);
        if !p.is_file() {
            return Err(PublishError::Invalid(format!("bundle file {} is missing", p.display())));
        }
    }
    check_cancel(cancel)?;
    let published = now();
    let entry = GalleryEntry::from_image(&img, &published);
    let (files, gallery_entries, wrote_index_html) = match dest {
        Destination::LocalDir { path } => publish_local(bundle_dir, &img, path, entry, opts, progress, cancel)?,
        Destination::Sftp { .. } => publish_sftp(bundle_dir, &img, dest, entry, opts, progress, cancel)?,
    };
    let base = opts.public_base_url.as_ref().map(|b| b.trim_end_matches('/').to_owned());
    // The gallery viewer opens the image named by the fragment.
    let url = base.as_ref().map(|b| format!("{b}/#{}", img.slug));
    let bundle_url = base.as_ref().map(|b| format!("{b}/{}/", img.slug));
    let mut webhook_error = None;
    if let Some(hook) = &opts.webhook_url {
        check_cancel(cancel)?;
        report(progress, PublishStage::Webhook, 0, 1, format!("notifying {hook}"));
        let payload = webhook_payload(&img, url.as_deref());
        let res = match webhook {
            Some(send) => send(hook, &payload),
            None => curl_webhook(hook, &payload),
        };
        webhook_error = res.err();
    }
    report(progress, PublishStage::Done, 1, 1, format!("published {}", img.slug));
    Ok(PublishReport { slug: img.slug, url, bundle_url, files, gallery_entries, wrote_index_html, webhook_error })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes).map_err(|e| PublishError::io(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| PublishError::io(path, e))
}

fn publish_local(
    bundle_dir: &Path,
    img: &GalleryImage,
    root: &Path,
    entry: GalleryEntry,
    opts: &PublishOptions,
    progress: &mut dyn FnMut(&PublishProgress),
    cancel: &AtomicBool,
) -> Result<(usize, usize, bool)> {
    let target = root.join(&img.slug);
    std::fs::create_dir_all(&target).map_err(|e| PublishError::io(&target, e))?;
    let names = bundle_file_names(img);
    let total = names.len();
    for (i, name) in names.iter().enumerate() {
        check_cancel(cancel)?;
        progress(&PublishProgress { stage: PublishStage::Upload, done: i, total, message: format!("copying {name}") });
        let (from, to) = (bundle_dir.join(name), target.join(name));
        std::fs::copy(&from, &to).map_err(|e| PublishError::io(&to, e))?;
    }
    check_cancel(cancel)?;
    progress(&PublishProgress { stage: PublishStage::Index, done: 0, total: 1, message: "updating index.json".into() });
    let index_path = root.join("index.json");
    let existing = match std::fs::read_to_string(&index_path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(PublishError::io(&index_path, e)),
    };
    let idx = merge_index(existing.as_deref(), entry, &opts.gallery_title, &now())?;
    write_atomic(&index_path, idx.to_json()?.as_bytes())?;
    let html = root.join("index.html");
    let wrote_html = opts.write_index_html && !html.exists();
    if wrote_html {
        std::fs::write(&html, INDEX_HTML).map_err(|e| PublishError::io(&html, e))?;
    }
    Ok((total, idx.images.len(), wrote_html))
}

// ---------------------------------------------------------------------------------------------
// SFTP
// ---------------------------------------------------------------------------------------------

/// Quote a path for an `sftp` batch file: double quotes, with `\`, `"` and the glob
/// characters `*?[` backslash-escaped. Local Windows paths use forward slashes.
pub fn sftp_quote(path: &str) -> String {
    let mut s = String::from("\"");
    for c in path.chars() {
        if matches!(c, '\\' | '"' | '*' | '?' | '[') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('"');
    s
}

fn local_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Join a remote directory and a name with `/`.
pub fn remote_join(dir: &str, name: &str) -> String {
    let d = dir.trim_end_matches('/');
    if d.is_empty() && dir.starts_with('/') {
        format!("/{name}")
    } else if d.is_empty() {
        name.to_string()
    } else {
        format!("{d}/{name}")
    }
}

fn validate_ssh_word(what: &str, v: &str) -> Result<()> {
    if v.is_empty() || v.starts_with('-') || v.chars().any(|c| c.is_whitespace() || c.is_control() || c == '@') {
        return Err(PublishError::Invalid(format!("invalid SFTP {what}: {v:?}")));
    }
    Ok(())
}

/// Command-line arguments for `sftp` running `batch_file` against the destination.
pub fn sftp_args(dest: &Destination, batch_file: &Path) -> Result<Vec<String>> {
    let Destination::Sftp { host, port, user, identity_file, .. } = dest else {
        return Err(PublishError::Invalid("not an SFTP destination".into()));
    };
    validate_ssh_word("host", host)?;
    validate_ssh_word("user", user)?;
    let mut args = vec![
        "-b".to_string(),
        batch_file.to_string_lossy().into_owned(),
        "-P".to_string(),
        port.to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ConnectTimeout=20".to_string(),
    ];
    if let Some(id) = identity_file {
        args.push("-i".into());
        args.push(id.to_string_lossy().into_owned());
    }
    args.push(format!("{user}@{host}"));
    Ok(args)
}

/// Batch commands that download the remote `index.json` and `index.html` (if present) into
/// `local_dir` as `remote-index.json` / `remote-index.html`. Missing files are not errors.
pub fn sftp_fetch_batch(remote_dir: &str, local_dir: &Path) -> String {
    let mut b = String::new();
    for (remote, local) in [("index.json", "remote-index.json"), ("index.html", "remote-index.html")] {
        b.push_str(&format!(
            "-get {} {}\n",
            sftp_quote(&remote_join(remote_dir, remote)),
            sftp_quote(&local_path(&local_dir.join(local)))
        ));
    }
    b
}

/// Batch commands that create `<remote_dir>/<slug>/`, upload `files` from `bundle_dir`, then
/// upload the merged index (and `index.html` when given) into the gallery root.
pub fn sftp_upload_batch(
    remote_dir: &str,
    slug: &str,
    bundle_dir: &Path,
    files: &[String],
    index_json: &Path,
    index_html: Option<&Path>,
) -> String {
    let target = remote_join(remote_dir, slug);
    let mut b = String::new();
    b.push_str(&format!("-mkdir {}\n", sftp_quote(remote_dir.trim_end_matches('/'))));
    b.push_str(&format!("-mkdir {}\n", sftp_quote(&target)));
    for f in files {
        b.push_str(&format!(
            "put {} {}\n",
            sftp_quote(&local_path(&bundle_dir.join(f))),
            sftp_quote(&remote_join(&target, f))
        ));
    }
    b.push_str(&format!(
        "put {} {}\n",
        sftp_quote(&local_path(index_json)),
        sftp_quote(&remote_join(remote_dir, "index.json"))
    ));
    if let Some(h) = index_html {
        b.push_str(&format!(
            "put {} {}\n",
            sftp_quote(&local_path(h)),
            sftp_quote(&remote_join(remote_dir, "index.html"))
        ));
    }
    b
}

/// Run `sftp` with a batch file, reporting each `put`/`get` echoed by sftp and killing the
/// process when `cancel` is set.
fn run_sftp(
    program: &Path,
    args: &[String],
    stage: PublishStage,
    total: usize,
    progress: &mut dyn FnMut(&PublishProgress),
    cancel: &AtomicBool,
) -> Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| PublishError::Sftp(format!("cannot run {}: {e}", program.display())))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let stdout = child.stdout.take();
    let out_thread = std::thread::spawn(move || {
        if let Some(s) = stdout {
            for line in BufReader::new(s).lines().map_while(std::result::Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        }
    });
    let stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut s) = stderr {
            let _ = std::io::Read::read_to_string(&mut s, &mut text);
        }
        text
    });
    let mut done = 0;
    let status = loop {
        while let Ok(line) = rx.try_recv() {
            let cmd = line.trim_start_matches("sftp> ").trim_start_matches('-');
            if cmd.starts_with("put ") || cmd.starts_with("get ") {
                done += 1;
                progress(&PublishProgress { stage, done: done.min(total), total, message: cmd.to_string() });
            }
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PublishError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(PublishError::Sftp(e.to_string())),
        }
    };
    let _ = out_thread.join();
    let stderr = err_thread.join().unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(PublishError::Sftp(format!("sftp exited with {status}: {}", stderr.trim())))
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let p = std::env::temp_dir().join(format!("astro-publish-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).map_err(|e| PublishError::io(&p, e))?;
        Ok(Self(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn publish_sftp(
    bundle_dir: &Path,
    img: &GalleryImage,
    dest: &Destination,
    entry: GalleryEntry,
    opts: &PublishOptions,
    progress: &mut dyn FnMut(&PublishProgress),
    cancel: &AtomicBool,
) -> Result<(usize, usize, bool)> {
    let Destination::Sftp { remote_dir, .. } = dest else { unreachable!("checked by caller") };
    let tmp = TempDir::new()?;
    // 1. Fetch the current index (and check for index.html).
    let fetch = tmp.0.join("fetch.batch");
    std::fs::write(&fetch, sftp_fetch_batch(remote_dir, &tmp.0)).map_err(|e| PublishError::io(&fetch, e))?;
    progress(&PublishProgress {
        stage: PublishStage::Prepare,
        done: 0,
        total: 2,
        message: "fetching remote index.json".into(),
    });
    run_sftp(&opts.sftp_program, &sftp_args(dest, &fetch)?, PublishStage::Prepare, 2, progress, cancel)?;
    check_cancel(cancel)?;
    // 2. Merge locally.
    let remote_index = std::fs::read_to_string(tmp.0.join("remote-index.json")).ok();
    let idx = merge_index(remote_index.as_deref(), entry, &opts.gallery_title, &now())?;
    let index_json = tmp.0.join("index.json");
    std::fs::write(&index_json, idx.to_json()?).map_err(|e| PublishError::io(&index_json, e))?;
    let html = (opts.write_index_html && !tmp.0.join("remote-index.html").exists()).then(|| tmp.0.join("index.html"));
    if let Some(h) = &html {
        std::fs::write(h, INDEX_HTML).map_err(|e| PublishError::io(h, e))?;
    }
    // 3. Upload bundle files, then the index.
    let files = bundle_file_names(img);
    let upload = tmp.0.join("upload.batch");
    let batch = sftp_upload_batch(remote_dir, &img.slug, bundle_dir, &files, &index_json, html.as_deref());
    std::fs::write(&upload, batch).map_err(|e| PublishError::io(&upload, e))?;
    let total = files.len() + 1 + usize::from(html.is_some());
    progress(&PublishProgress {
        stage: PublishStage::Upload,
        done: 0,
        total,
        message: format!("uploading {}", img.slug),
    });
    run_sftp(&opts.sftp_program, &sftp_args(dest, &upload)?, PublishStage::Upload, total, progress, cancel)?;
    Ok((files.len(), idx.images.len(), html.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::tests::make_bundle;
    use std::cell::RefCell;

    #[test]
    fn local_publish_twice_replaces_by_slug() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("build");
        let root = tmp.path().join("www");
        let a = make_bundle(&build, "a", "First", "2025-01-01");
        let b = make_bundle(&build, "b", "Second", "2025-02-01");
        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let hook_calls = RefCell::new(Vec::new());
        let hook = |url: &str, v: &Value| {
            hook_calls.borrow_mut().push((url.to_string(), v.clone()));
            Ok::<(), String>(())
        };
        let opts = PublishOptions {
            public_base_url: Some("https://example.org/g/".into()),
            webhook_url: Some("https://hooks.example.org/x".into()),
            ..Default::default()
        };
        let dest = Destination::LocalDir { path: root.clone() };
        let r = publish(&a.path, &dest, &opts, Some(&hook), &mut |p| events.push(p.clone()), &cancel).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://example.org/g/#a"));
        assert_eq!(r.bundle_url.as_deref(), Some("https://example.org/g/a/"));
        assert!(r.wrote_index_html && r.webhook_error.is_none());
        assert_eq!(r.files, a.image.files.len() + 1);
        assert!(events.iter().any(|e| e.stage == PublishStage::Upload));
        assert_eq!(events.last().unwrap().stage, PublishStage::Done);
        let r = publish(&b.path, &dest, &opts, Some(&hook), &mut |_| {}, &cancel).unwrap();
        assert!(!r.wrote_index_html);
        assert_eq!(r.gallery_entries, 2);
        // Re-publish "a" with a new title: replaced in place, "b" kept.
        let a2 = make_bundle(&build, "a", "First (reprocessed)", "2025-01-01");
        let r = publish(&a2.path, &dest, &opts, Some(&hook), &mut |_| {}, &cancel).unwrap();
        assert_eq!(r.gallery_entries, 2);
        let idx: crate::gallery::GalleryIndex =
            serde_json::from_str(&std::fs::read_to_string(root.join("index.json")).unwrap()).unwrap();
        let v: Vec<(&str, &str)> = idx.images.iter().map(|e| (e.slug.as_str(), e.title.as_str())).collect();
        assert_eq!(v, [("b", "Second"), ("a", "First (reprocessed)")]);
        assert_eq!(idx.images[1].annotated.as_deref(), Some("a/annotated.jpg"));
        assert!(root.join("a/web.jpg").is_file() && root.join("b/image.json").is_file());
        assert!(crate::bundle::verify_bundle(&root.join("a")).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(root.join("index.html")).unwrap(), INDEX_HTML);
        let calls = hook_calls.borrow();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].1, json!({"slug": "a", "title": "First", "url": "https://example.org/g/#a"}));
        // Cancellation.
        cancel.store(true, Ordering::Relaxed);
        let err = publish(&b.path, &dest, &opts, None, &mut |_| {}, &cancel).unwrap_err();
        assert!(matches!(err, PublishError::Cancelled));
    }

    #[test]
    fn sftp_batches_and_args() {
        let dest = Destination::Sftp {
            host: "nas.local".into(),
            port: 2222,
            user: "astro".into(),
            remote_dir: "/srv/www/gallery/".into(),
            identity_file: Some(PathBuf::from("C:/Users/me/.ssh/id_ed25519")),
        };
        let args = sftp_args(&dest, Path::new("C:/tmp/up.batch")).unwrap();
        assert_eq!(
            args,
            [
                "-b",
                "C:/tmp/up.batch",
                "-P",
                "2222",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=20",
                "-i",
                "C:/Users/me/.ssh/id_ed25519",
                "astro@nas.local"
            ]
        );
        let fetch = sftp_fetch_batch("/srv/www/gallery/", Path::new("C:\\Temp\\x"));
        assert_eq!(
            fetch,
            "-get \"/srv/www/gallery/index.json\" \"C:/Temp/x/remote-index.json\"\n\
             -get \"/srv/www/gallery/index.html\" \"C:/Temp/x/remote-index.html\"\n"
        );
        let files = vec!["web.jpg".to_string(), "image.json".to_string()];
        let up = sftp_upload_batch(
            "/srv/www/gallery/",
            "m42",
            Path::new("D:/out/m42"),
            &files,
            Path::new("C:/Temp/x/index.json"),
            Some(Path::new("C:/Temp/x/index.html")),
        );
        let lines: Vec<&str> = up.lines().collect();
        assert_eq!(
            lines,
            [
                "-mkdir \"/srv/www/gallery\"",
                "-mkdir \"/srv/www/gallery/m42\"",
                "put \"D:/out/m42/web.jpg\" \"/srv/www/gallery/m42/web.jpg\"",
                "put \"D:/out/m42/image.json\" \"/srv/www/gallery/m42/image.json\"",
                "put \"C:/Temp/x/index.json\" \"/srv/www/gallery/index.json\"",
                "put \"C:/Temp/x/index.html\" \"/srv/www/gallery/index.html\"",
            ]
        );
        assert_eq!(sftp_quote("a \"b\"*[c]?"), "\"a \\\"b\\\"\\*\\[c]\\?\"");
        assert_eq!(remote_join("gallery", "x"), "gallery/x");
        assert_eq!(remote_join("/", "x"), "/x");
        assert_eq!(remote_join("", "x"), "x");
        let bad = Destination::Sftp {
            host: "-oProxyCommand=evil".into(),
            port: 22,
            user: "u".into(),
            remote_dir: "g".into(),
            identity_file: None,
        };
        assert!(sftp_args(&bad, Path::new("b")).is_err());
        assert!(sftp_args(&Destination::LocalDir { path: "x".into() }, Path::new("b")).is_err());
        let json = serde_json::to_value(&dest).unwrap();
        assert_eq!(json["kind"], "sftp");
        let back: Destination =
            serde_json::from_value(json!({"kind": "sftp", "host": "h", "user": "u", "remote_dir": "g"})).unwrap();
        assert!(matches!(back, Destination::Sftp { port: 22, .. }));
    }

    #[test]
    fn sftp_publish_with_fake_client_fails_cleanly() {
        // A missing sftp executable surfaces as an error, not a panic or hang.
        let tmp = tempfile::tempdir().unwrap();
        let b = make_bundle(tmp.path(), "x", "X", "2025-01-01");
        let dest = Destination::Sftp {
            host: "h".into(),
            port: 22,
            user: "u".into(),
            remote_dir: "g".into(),
            identity_file: None,
        };
        let opts = PublishOptions { sftp_program: tmp.path().join("no-such-sftp.exe"), ..Default::default() };
        let err = publish(&b.path, &dest, &opts, None, &mut |_| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(err, PublishError::Sftp(_)), "{err}");
    }
}
