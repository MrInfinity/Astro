//! Static publication bundles: `<slug>/` with JPEGs, annotation, card, `image.json` and
//! `index.md` (layout documented in the crate root).

use std::path::{Path, PathBuf};

use astro_core::Image;
use astro_sky::Catalog;
use astro_solve::{Wcs, WcsSummary};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::annotate::{AnnotationOptions, annotate, scale_wcs};
use crate::card::{AcquisitionCard, Gear, LightGroup, format_dec, format_duration, format_ra};
use crate::metadata::ImageMetadata;
use crate::resize::{ResampleFilter, fit_long_edge, resize};
use crate::web::encode_jpeg;
use crate::{PublishError, Result};

/// Schema identifier of `image.json`.
pub const GALLERY_IMAGE_SCHEMA: &str = "astro-app/gallery-image@1";

/// Options for [`build_bundle`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BundleOptions {
    /// JPEG quality.
    pub quality: u8,
    /// Long edge of `web.jpg`.
    pub web_long_edge: usize,
    /// Long edge of `large.jpg` (written only when the image is larger than this).
    pub large_long_edge: Option<usize>,
    /// Long edge of `thumb.jpg`.
    pub thumb_long_edge: usize,
    /// Long edge of `annotated.jpg` (the SVG overlay uses the same pixel grid).
    pub annotated_long_edge: usize,
    /// Resampling kernel.
    pub filter: ResampleFilter,
    /// Resample in linear light.
    pub linear_light: bool,
    /// Annotation settings.
    pub annotation: AnnotationOptions,
}

impl Default for BundleOptions {
    fn default() -> Self {
        Self {
            quality: 90,
            web_long_edge: 2048,
            large_long_edge: Some(4096),
            thumb_long_edge: 512,
            annotated_long_edge: 4096,
            filter: ResampleFilter::Lanczos3,
            linear_light: true,
            annotation: AnnotationOptions::default(),
        }
    }
}

/// Inputs for [`build_bundle`].
#[derive(Clone, Debug)]
pub struct BundleInputs<'a> {
    /// The processed, display-stretched image (values in [0, 1], 1 or 3 channels).
    pub image: &'a Image,
    /// Acquisition card (also the source of title, target, gear and integration).
    pub card: &'a AcquisitionCard,
    /// Extra metadata (artist, copyright, ISO, focal length, …); empty fields are filled from
    /// the card.
    pub metadata: ImageMetadata,
    /// Image date (ISO 8601); defaults to the last card date.
    pub date: Option<String>,
    /// WCS of `image`'s pixel grid, for the annotation and field summary.
    pub wcs: Option<&'a Wcs>,
    /// Catalog for the annotation (annotation is skipped without WCS and catalog).
    pub catalog: Option<&'a Catalog>,
    /// Output options.
    pub options: BundleOptions,
}

/// Right ascension / declination in degrees and formatted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Coords {
    /// Degrees, J2000.
    pub ra_deg: f64,
    /// Degrees, J2000.
    pub dec_deg: f64,
    /// `05h 35m 17.3s`.
    pub ra: String,
    /// `-05° 23' 28"`.
    pub dec: String,
}

/// Integration summary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Integration {
    /// Total integration, seconds.
    pub total_s: f64,
    /// Human-readable total (`4h 05m`).
    pub total: String,
    /// Number of light frames.
    pub frames: u32,
    /// Light frame groups.
    pub lights: Vec<LightGroup>,
    /// Acquisition nights.
    pub nights: Vec<String>,
}

/// One file of the bundle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BundleFile {
    /// File name inside the bundle directory.
    pub name: String,
    /// Role: `full`, `large`, `web`, `thumb`, `annotated`, `annotated_svg`, `annotation`,
    /// `card`, `card_svg`, `card_md`, `card_json`, `index_md`.
    pub role: String,
    /// MIME type.
    pub mime: String,
    /// Size in bytes.
    pub bytes: u64,
    /// SHA-256 of the contents, lower-case hex.
    pub sha256: String,
    /// Pixel width (images only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<usize>,
    /// Pixel height (images only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<usize>,
}

/// A thumbnail / preview reference.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thumbnail {
    /// File name inside the bundle.
    pub file: String,
    /// Width, px.
    pub width: usize,
    /// Height, px.
    pub height: usize,
}

/// `image.json` (`astro-app/gallery-image@1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GalleryImage {
    /// Always [`GALLERY_IMAGE_SCHEMA`].
    pub schema: String,
    /// URL-safe identifier, also the directory name.
    pub slug: String,
    /// Title.
    pub title: String,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Image date (ISO 8601).
    #[serde(default)]
    pub date: Option<String>,
    /// Target name.
    pub target: String,
    /// Target coordinates.
    #[serde(default)]
    pub coords: Option<Coords>,
    /// Integration summary.
    #[serde(default)]
    pub integration: Integration,
    /// Equipment.
    #[serde(default)]
    pub gear: Gear,
    /// Site.
    #[serde(default)]
    pub site: Option<String>,
    /// Bortle class.
    #[serde(default)]
    pub bortle: Option<u8>,
    /// Guiding RMS, arcsec.
    #[serde(default)]
    pub guide_rms_arcsec: Option<f64>,
    /// Processing steps.
    #[serde(default)]
    pub processing: Vec<String>,
    /// Author.
    #[serde(default)]
    pub author: Option<String>,
    /// Copyright / license.
    #[serde(default)]
    pub copyright: Option<String>,
    /// Full-resolution width, px.
    pub width: usize,
    /// Full-resolution height, px.
    pub height: usize,
    /// Plate-solution summary (centre, scale, rotation, field size).
    #[serde(default)]
    pub field: Option<WcsSummary>,
    /// Every file of the bundle except `image.json` itself.
    pub files: Vec<BundleFile>,
    /// Preview images, smallest first.
    pub thumbnails: Vec<Thumbnail>,
    /// Creation time (RFC 3339).
    pub created: String,
    /// Producing software.
    pub generator: String,
}

impl GalleryImage {
    /// The file with the given role.
    pub fn file(&self, role: &str) -> Option<&BundleFile> {
        self.files.iter().find(|f| f.role == role)
    }
}

/// Result of [`build_bundle`].
#[derive(Clone, Debug, PartialEq)]
pub struct Bundle {
    /// The bundle directory (`<dir>/<slug>`).
    pub path: PathBuf,
    /// Contents of `image.json`.
    pub image: GalleryImage,
}

/// Whether `slug` is a safe single path segment: 1–100 of `[A-Za-z0-9_-]`.
pub fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty() && slug.len() <= 100 && slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Make a slug from free text: lower-case ASCII alphanumerics separated by single dashes.
pub fn slugify(text: &str) -> String {
    let mut s = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-');
    let s: String = s.chars().take(80).collect();
    if s.is_empty() { "image".into() } else { s.trim_end_matches('-').to_string() }
}

/// Lower-case hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn generator() -> String {
    format!("astro-app {}", env!("CARGO_PKG_VERSION"))
}

/// Fill empty metadata fields from the card.
pub fn metadata_from_card(card: &AcquisitionCard, base: &ImageMetadata) -> ImageMetadata {
    let mut m = base.clone();
    if m.title.is_empty() {
        m.title = if card.title.is_empty() { card.target.clone() } else { card.title.clone() };
    }
    if m.target.is_none() && !card.target.is_empty() {
        m.target = Some(card.target.clone());
    }
    m.ra_deg = m.ra_deg.or(card.ra_deg);
    m.dec_deg = m.dec_deg.or(card.dec_deg);
    if m.total_integration_s.is_none() && card.total_integration() > 0.0 {
        m.total_integration_s = Some(card.total_integration());
    }
    if m.frames.is_none() && card.total_frames() > 0 {
        m.frames = Some(card.total_frames());
    }
    if m.exposure_time_s.is_none()
        && let Some(main) = card
            .lights
            .iter()
            .max_by(|a, b| (a.count as f64 * a.exposure_s).total_cmp(&(b.count as f64 * b.exposure_s)))
    {
        m.exposure_time_s = Some(main.exposure_s);
    }
    if m.date_time_original.is_none() {
        m.date_time_original = card.dates.first().cloned();
    }
    let g = &mut m.gear;
    let cg = &card.gear;
    for (dst, src) in [
        (&mut g.camera, &cg.camera),
        (&mut g.telescope, &cg.telescope),
        (&mut g.mount, &cg.mount),
        (&mut g.filter, &cg.filter),
        (&mut g.guiding, &cg.guiding),
    ] {
        if dst.is_none() {
            dst.clone_from(src);
        }
    }
    if g.other.is_empty() {
        g.other.clone_from(&cg.other);
    }
    if m.site.is_none() {
        m.site.clone_from(&card.site);
    }
    if m.artist.is_none() {
        m.artist.clone_from(&card.author);
    }
    if m.software.is_none() {
        m.software = Some(generator());
    }
    if m.description.is_none() {
        let total = card.total_integration();
        let mut d = m.target.clone().unwrap_or_else(|| m.title.clone());
        if total > 0.0 {
            d.push_str(&format!(", {} total integration", format_duration(total)));
        }
        if let Some(c) = &m.gear.camera {
            d.push_str(&format!(", {c}"));
        }
        if let Some(t) = &m.gear.telescope {
            d.push_str(&format!(" on {t}"));
        }
        m.description = Some(d);
    }
    m
}

struct Writer<'a> {
    dir: &'a Path,
    files: Vec<BundleFile>,
}

impl Writer<'_> {
    fn write(&mut self, name: &str, role: &str, mime: &str, bytes: &[u8], size: Option<(usize, usize)>) -> Result<()> {
        let path = self.dir.join(name);
        std::fs::write(&path, bytes).map_err(|e| PublishError::io(&path, e))?;
        self.files.push(BundleFile {
            name: name.into(),
            role: role.into(),
            mime: mime.into(),
            bytes: bytes.len() as u64,
            sha256: sha256_hex(bytes),
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
        });
        Ok(())
    }
}

/// Build `<dir>/<slug>/` (see the crate docs for the layout) and return its `image.json`.
pub fn build_bundle(dir: &Path, slug: &str, inputs: &BundleInputs) -> Result<Bundle> {
    if !is_valid_slug(slug) {
        return Err(PublishError::Invalid(format!("invalid slug {slug:?} (use letters, digits, '-' and '_')")));
    }
    let img = inputs.image;
    if img.channels() != 1 && img.channels() != 3 {
        return Err(PublishError::Invalid(format!("cannot publish {}-channel images", img.channels())));
    }
    let opts = &inputs.options;
    let card = inputs.card;
    let out_dir = dir.join(slug);
    std::fs::create_dir_all(&out_dir).map_err(|e| PublishError::io(&out_dir, e))?;
    let meta = metadata_from_card(card, &inputs.metadata);
    let mut w = Writer { dir: &out_dir, files: Vec::new() };
    let (fw, fh) = (img.width(), img.height());
    let q = opts.quality;
    let scaled = |edge: usize| -> Option<Image> {
        let (sw, sh) = fit_long_edge(fw, fh, edge);
        ((sw, sh) != (fw, fh)).then(|| resize(img, sw, sh, opts.filter, opts.linear_light))
    };

    w.write("full.jpg", "full", "image/jpeg", &encode_jpeg(img, q, Some(&meta))?, Some((fw, fh)))?;
    if let Some(edge) = opts.large_long_edge
        && let Some(large) = scaled(edge)
    {
        let size = (large.width(), large.height());
        w.write("large.jpg", "large", "image/jpeg", &encode_jpeg(&large, q, Some(&meta))?, Some(size))?;
    }
    let web = scaled(opts.web_long_edge);
    let web_img = web.as_ref().unwrap_or(img);
    let web_size = (web_img.width(), web_img.height());
    w.write("web.jpg", "web", "image/jpeg", &encode_jpeg(web_img, q, Some(&meta))?, Some(web_size))?;
    let thumb = scaled(opts.thumb_long_edge);
    let thumb_img = thumb.as_ref().unwrap_or(img);
    let thumb_size = (thumb_img.width(), thumb_img.height());
    w.write("thumb.jpg", "thumb", "image/jpeg", &encode_jpeg(thumb_img, q.min(85), None)?, Some(thumb_size))?;

    if let (Some(wcs), Some(catalog)) = (inputs.wcs, inputs.catalog) {
        let (aw, ah) = fit_long_edge(fw, fh, opts.annotated_long_edge);
        let base = scaled(opts.annotated_long_edge);
        let base_img = base.as_ref().unwrap_or(img);
        let factor = aw as f64 / fw as f64;
        let awcs = if (aw, ah) == (fw, fh) { wcs.clone() } else { scale_wcs(wcs, factor) };
        let ann = annotate(&awcs, aw, ah, catalog, &opts.annotation);
        let jpg = ann.composite(base_img)?.encode_jpeg(q)?;
        w.write(
            "annotated.jpg",
            "annotated",
            "image/jpeg",
            &crate::metadata::embed_metadata(&jpg, &meta)?,
            Some((aw, ah)),
        )?;
        w.write("annotated.svg", "annotated_svg", "image/svg+xml", ann.to_svg().as_bytes(), Some((aw, ah)))?;
        let json = serde_json::to_vec_pretty(&ann)?;
        w.write("annotation.json", "annotation", "application/json", &json, None)?;
    }

    let card_canvas = card.render();
    let card_size = (card_canvas.width, card_canvas.height);
    w.write("card.png", "card", "image/png", &card_canvas.encode_png()?, Some(card_size))?;
    w.write("card.svg", "card_svg", "image/svg+xml", card.to_svg().as_bytes(), Some(card_size))?;
    let card_md = card.to_markdown();
    w.write("card.md", "card_md", "text/markdown", card_md.as_bytes(), None)?;
    w.write("card.json", "card_json", "application/json", &serde_json::to_vec_pretty(&card.to_json())?, None)?;

    let title = meta.title.clone();
    let has_annotated = w.files.iter().any(|f| f.role == "annotated");
    let mut md = format!("# {title}\n\n![{title}](web.jpg)\n\n[Full resolution](full.jpg)");
    if has_annotated {
        md.push_str(" · [Annotated](annotated.jpg)");
    }
    md.push_str(" · [Acquisition card](card.png)\n\n");
    if let Some(d) = &inputs.metadata.description {
        md.push_str(&format!("{d}\n\n"));
    }
    // The card's own H1 duplicates the title.
    let body = card_md.split_once('\n').map(|(_, rest)| rest.trim_start()).unwrap_or("");
    md.push_str(body);
    w.write("index.md", "index_md", "text/markdown", md.as_bytes(), None)?;

    let mut thumbnails = vec![Thumbnail { file: "thumb.jpg".into(), width: thumb_size.0, height: thumb_size.1 }];
    if web_size != thumb_size {
        thumbnails.push(Thumbnail { file: "web.jpg".into(), width: web_size.0, height: web_size.1 });
    }
    let total = card.total_integration();
    let image = GalleryImage {
        schema: GALLERY_IMAGE_SCHEMA.into(),
        slug: slug.into(),
        title,
        description: meta.description.clone(),
        date: inputs.date.clone().or_else(|| card.dates.last().cloned()),
        target: card.target.clone(),
        coords: card.ra_deg.zip(card.dec_deg).map(|(ra, dec)| Coords {
            ra_deg: ra,
            dec_deg: dec,
            ra: format_ra(ra),
            dec: format_dec(dec),
        }),
        integration: Integration {
            total_s: total,
            total: format_duration(total),
            frames: card.total_frames(),
            lights: card.lights.clone(),
            nights: card.dates.clone(),
        },
        gear: meta.gear.clone(),
        site: card.site.clone(),
        bortle: card.bortle,
        guide_rms_arcsec: card.guide_rms_arcsec,
        processing: card.processing.clone(),
        author: meta.artist.clone(),
        copyright: meta.copyright.clone(),
        width: fw,
        height: fh,
        field: inputs.wcs.map(|wcs| wcs.summary(fw, fh)),
        files: w.files,
        thumbnails,
        created: jiff::Timestamp::now().to_string(),
        generator: generator(),
    };
    let path = out_dir.join("image.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&image)?).map_err(|e| PublishError::io(&path, e))?;
    Ok(Bundle { path: out_dir, image })
}

/// Read `image.json` from a bundle directory.
pub fn read_bundle(bundle_dir: &Path) -> Result<GalleryImage> {
    let path = bundle_dir.join("image.json");
    let text = std::fs::read_to_string(&path).map_err(|e| PublishError::io(&path, e))?;
    let img: GalleryImage = serde_json::from_str(&text)?;
    if img.schema != GALLERY_IMAGE_SCHEMA {
        return Err(PublishError::Invalid(format!("{}: unexpected schema {}", path.display(), img.schema)));
    }
    if !is_valid_slug(&img.slug) {
        return Err(PublishError::Invalid(format!("{}: invalid slug {:?}", path.display(), img.slug)));
    }
    for f in &img.files {
        if !is_valid_file_name(&f.name) {
            return Err(PublishError::Invalid(format!("{}: invalid file name {:?}", path.display(), f.name)));
        }
    }
    Ok(img)
}

/// A plain file name (no separators, not `.`/`..`).
pub(crate) fn is_valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Recompute file hashes and compare with `image.json`; returns the names that differ.
pub fn verify_bundle(bundle_dir: &Path) -> Result<Vec<String>> {
    let img = read_bundle(bundle_dir)?;
    let mut bad = Vec::new();
    for f in &img.files {
        let path = bundle_dir.join(&f.name);
        match std::fs::read(&path) {
            Ok(b) if b.len() as u64 == f.bytes && sha256_hex(&b) == f.sha256 => {}
            _ => bad.push(f.name.clone()),
        }
    }
    Ok(bad)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::card::tests::sample_card;

    pub(crate) fn synthetic_image(w: usize, h: usize) -> Image {
        let mut data = vec![0.08f32; w * h * 3];
        for c in 0..3 {
            for y in 0..h {
                for x in 0..w {
                    let d = ((x as f32 - w as f32 / 2.0).powi(2) + (y as f32 - h as f32 / 2.0).powi(2)).sqrt();
                    data[c * w * h + y * w + x] += 0.6 * (-d / (w as f32 / 6.0)).exp() * (1.0 - 0.2 * c as f32);
                }
            }
        }
        Image::from_planar(w, h, 3, data).unwrap()
    }

    pub(crate) fn make_bundle(dir: &Path, slug: &str, title: &str, date: &str) -> Bundle {
        let img = synthetic_image(320, 200);
        let mut card = sample_card();
        card.title = title.into();
        let catalog = Catalog::parse_str(
            "Name;Type;RA;Dec;MajAx;MinAx;PosAng;M;Common names\nNGC1976;Cl+N;05:35:16.50;-05:23:23.0;10.0;8.0;30;042;Orion Nebula\n",
        )
        .unwrap();
        let wcs = Wcs::simple(83.81875, -5.3897, 159.5, 99.5, 6.0, 0.0);
        let inputs = BundleInputs {
            image: &img,
            card: &card,
            metadata: ImageMetadata { copyright: Some("CC BY 4.0".into()), iso: Some(800), ..Default::default() },
            date: Some(date.into()),
            wcs: Some(&wcs),
            catalog: Some(&catalog),
            options: BundleOptions {
                web_long_edge: 256,
                large_long_edge: Some(300),
                thumb_long_edge: 64,
                annotated_long_edge: 256,
                ..Default::default()
            },
        };
        build_bundle(dir, slug, &inputs).unwrap()
    }

    #[test]
    fn bundle_layout_and_hashes() {
        let tmp = tempfile::tempdir().unwrap();
        let b = make_bundle(tmp.path(), "m42-2025", "Orion", "2025-12-03");
        let names: Vec<&str> = b.image.files.iter().map(|f| f.name.as_str()).collect();
        for n in [
            "full.jpg",
            "large.jpg",
            "web.jpg",
            "thumb.jpg",
            "annotated.jpg",
            "annotated.svg",
            "annotation.json",
            "card.png",
            "card.svg",
            "card.md",
            "card.json",
            "index.md",
        ] {
            assert!(names.contains(&n), "{n} missing: {names:?}");
            assert!(b.path.join(n).is_file());
        }
        assert!(b.path.join("image.json").is_file());
        assert_eq!(b.image.file("web").unwrap().width, Some(256));
        assert_eq!(b.image.file("web").unwrap().height, Some(160));
        assert_eq!(b.image.file("large").unwrap().width, Some(300));
        assert_eq!(b.image.thumbnails[0].width, 64);
        for f in &b.image.files {
            let bytes = std::fs::read(b.path.join(&f.name)).unwrap();
            assert_eq!(f.bytes, bytes.len() as u64);
            assert_eq!(f.sha256, sha256_hex(&bytes));
            assert_eq!(f.sha256.len(), 64);
        }
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let back = read_bundle(&b.path).unwrap();
        assert_eq!(back.files, b.image.files);
        assert_eq!(back.slug, "m42-2025");
        assert_eq!(back.integration.total, "4h 05m");
        assert!(back.field.is_some());
        assert!(verify_bundle(&b.path).unwrap().is_empty());
        std::fs::write(b.path.join("card.md"), "tampered").unwrap();
        assert_eq!(verify_bundle(&b.path).unwrap(), vec!["card.md".to_string()]);
        let md = std::fs::read_to_string(b.path.join("index.md")).unwrap();
        assert!(md.starts_with("# Orion\n") && md.contains("(annotated.jpg)") && md.contains("## Equipment"));
        let full = std::fs::read(b.path.join("full.jpg")).unwrap();
        let (exif, xmp) = crate::metadata::read_jpeg_metadata(&full).unwrap();
        assert_eq!(exif.unwrap()[&crate::metadata::tags::COPYRIGHT].as_str(), Some("CC BY 4.0"));
        assert!(xmp.unwrap().contains("<astro:Target>M 42</astro:Target>"));
        assert!(build_bundle(tmp.path(), "../x", &BundleInputs { ..bundle_inputs_stub() }).is_err());
    }

    fn bundle_inputs_stub() -> BundleInputs<'static> {
        static IMG: std::sync::OnceLock<Image> = std::sync::OnceLock::new();
        static CARD: std::sync::OnceLock<AcquisitionCard> = std::sync::OnceLock::new();
        BundleInputs {
            image: IMG.get_or_init(|| Image::new(4, 4, 3)),
            card: CARD.get_or_init(AcquisitionCard::default),
            metadata: ImageMetadata::default(),
            date: None,
            wcs: None,
            catalog: None,
            options: BundleOptions::default(),
        }
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("M 42 — Orion Nebula (2025)"), "m-42-orion-nebula-2025");
        assert_eq!(slugify("***"), "image");
        assert!(is_valid_slug("m42_2025-a"));
        assert!(!is_valid_slug("a/b") && !is_valid_slug("..") && !is_valid_slug(""));
    }
}
