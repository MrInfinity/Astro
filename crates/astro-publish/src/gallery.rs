//! Gallery root `index.json` (`astro-app/gallery@1`) and the static `index.html` viewer.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Result;
use crate::bundle::GalleryImage;

/// Schema identifier of the gallery root `index.json`.
pub const GALLERY_SCHEMA: &str = "astro-app/gallery@1";

/// Self-contained static gallery page (vanilla HTML/CSS/JS) that reads `index.json`.
pub const INDEX_HTML: &str = include_str!("gallery.html");

/// One gallery entry. Paths are relative to the gallery root.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GalleryEntry {
    /// Bundle directory name.
    pub slug: String,
    /// Title.
    pub title: String,
    /// Image date (ISO 8601).
    #[serde(default)]
    pub date: Option<String>,
    /// Target name.
    #[serde(default)]
    pub target: Option<String>,
    /// When the entry was (last) published, RFC 3339.
    pub published: String,
    /// Thumbnail path (`<slug>/thumb.jpg`).
    pub thumb: String,
    /// Web-size image path.
    pub web: String,
    /// Full-resolution image path.
    pub full: String,
    /// Large (4096) image path, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub large: Option<String>,
    /// Annotated image path, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotated: Option<String>,
    /// Card image path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    /// Total integration, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_s: Option<f64>,
    /// Human-readable integration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<String>,
    /// Full-resolution width.
    #[serde(default)]
    pub width: usize,
    /// Full-resolution height.
    #[serde(default)]
    pub height: usize,
    /// Unknown fields, preserved on merge.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl GalleryEntry {
    /// Entry for a bundle's `image.json`, stamped `published`.
    pub fn from_image(img: &GalleryImage, published: &str) -> Self {
        let p = |role: &str| img.file(role).map(|f| format!("{}/{}", img.slug, f.name));
        Self {
            slug: img.slug.clone(),
            title: img.title.clone(),
            date: img.date.clone(),
            target: (!img.target.is_empty()).then(|| img.target.clone()),
            published: published.into(),
            thumb: p("thumb").unwrap_or_else(|| format!("{}/thumb.jpg", img.slug)),
            web: p("web").unwrap_or_else(|| format!("{}/web.jpg", img.slug)),
            full: p("full").unwrap_or_else(|| format!("{}/full.jpg", img.slug)),
            large: p("large"),
            annotated: p("annotated"),
            card: p("card"),
            integration_s: (img.integration.total_s > 0.0).then_some(img.integration.total_s),
            integration: (img.integration.total_s > 0.0).then(|| img.integration.total.clone()),
            width: img.width,
            height: img.height,
            extra: Map::new(),
        }
    }

    fn sort_key(&self) -> &str {
        self.date.as_deref().unwrap_or(&self.published)
    }
}

/// The gallery root `index.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GalleryIndex {
    /// Always [`GALLERY_SCHEMA`].
    pub schema: String,
    /// Gallery title shown by the page.
    #[serde(default)]
    pub title: String,
    /// Last update, RFC 3339.
    #[serde(default)]
    pub updated: String,
    /// Entries, newest first.
    #[serde(default)]
    pub images: Vec<GalleryEntry>,
    /// Unknown fields, preserved on merge.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl GalleryIndex {
    /// An empty gallery.
    pub fn new(title: &str) -> Self {
        Self {
            schema: GALLERY_SCHEMA.into(),
            title: title.into(),
            updated: String::new(),
            images: Vec::new(),
            extra: Map::new(),
        }
    }

    /// Insert or replace (by slug) an entry and keep the list newest first (by image date,
    /// falling back to the publish time).
    pub fn upsert(&mut self, entry: GalleryEntry, now: &str) {
        self.images.retain(|e| e.slug != entry.slug);
        self.images.insert(0, entry);
        // Stable: among equal dates the just-published entry stays first.
        self.images.sort_by(|a, b| b.sort_key().cmp(a.sort_key()));
        self.updated = now.into();
    }

    /// Serialize as pretty JSON.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }
}

/// Parse an existing `index.json` (or start a new gallery when absent / empty) and upsert
/// `entry`. A file with a different schema is an error rather than being overwritten.
pub fn merge_index(
    existing: Option<&str>,
    entry: GalleryEntry,
    gallery_title: &str,
    now: &str,
) -> Result<GalleryIndex> {
    let mut idx = match existing.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => {
            let idx: GalleryIndex = serde_json::from_str(text)?;
            if idx.schema != GALLERY_SCHEMA {
                return Err(crate::PublishError::Invalid(format!("gallery index has schema {}", idx.schema)));
            }
            idx
        }
        None => GalleryIndex::new(gallery_title),
    };
    if idx.title.is_empty() {
        idx.title = gallery_title.into();
    }
    idx.upsert(entry, now);
    Ok(idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(slug: &str, date: &str) -> GalleryEntry {
        GalleryEntry {
            slug: slug.into(),
            title: slug.to_uppercase(),
            date: Some(date.into()),
            target: None,
            published: "2026-01-01T00:00:00Z".into(),
            thumb: format!("{slug}/thumb.jpg"),
            web: format!("{slug}/web.jpg"),
            full: format!("{slug}/full.jpg"),
            large: None,
            annotated: None,
            card: None,
            integration_s: None,
            integration: None,
            width: 10,
            height: 10,
            extra: Map::new(),
        }
    }

    #[test]
    fn merge_orders_and_replaces() {
        let idx = merge_index(None, entry("a", "2025-01-01"), "G", "t1").unwrap();
        let text = idx.to_json().unwrap();
        let idx = merge_index(Some(&text), entry("b", "2025-06-01"), "G", "t2").unwrap();
        let idx = merge_index(Some(&idx.to_json().unwrap()), entry("c", "2024-01-01"), "G", "t3").unwrap();
        let slugs: Vec<&str> = idx.images.iter().map(|e| e.slug.as_str()).collect();
        assert_eq!(slugs, ["b", "a", "c"]);
        let mut e = entry("a", "2025-01-01");
        e.title = "new".into();
        let idx = merge_index(Some(&idx.to_json().unwrap()), e, "G", "t4").unwrap();
        assert_eq!(idx.images.len(), 3);
        assert_eq!(idx.images[1].title, "new");
        assert_eq!(idx.updated, "t4");
        // Unknown fields survive.
        let mut v: Value = serde_json::from_str(&idx.to_json().unwrap()).unwrap();
        v["custom"] = Value::Bool(true);
        v["images"][0]["likes"] = Value::from(3);
        let idx = merge_index(Some(&v.to_string()), entry("d", "2020-01-01"), "G", "t5").unwrap();
        let v2: Value = serde_json::from_str(&idx.to_json().unwrap()).unwrap();
        assert_eq!(v2["custom"], Value::Bool(true));
        assert_eq!(v2["images"][0]["likes"], Value::from(3));
        assert!(merge_index(Some("{\"schema\":\"x@1\"}"), entry("e", "x"), "G", "t").is_err());
        assert!(INDEX_HTML.contains("index.json"));
    }
}
