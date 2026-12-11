//! Acquisition cards: a summary of target, gear, acquisition and processing as JSON, Markdown,
//! SVG and PNG (drawn with the built-in bitmap font), plus a recipe-to-text helper.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::font;
use crate::metadata::{fmt_num, xml_escape};
use crate::raster::{Canvas, Rgb};
use crate::{PublishError, Result};

/// Schema identifier written into `card.json`.
pub const CARD_SCHEMA: &str = "astro-app/card@1";

/// Equipment used for an image.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gear {
    /// Imaging camera.
    pub camera: Option<String>,
    /// Telescope or lens.
    pub telescope: Option<String>,
    /// Mount / tracker.
    pub mount: Option<String>,
    /// Filter(s).
    pub filter: Option<String>,
    /// Guiding setup (guide scope, camera, software).
    pub guiding: Option<String>,
    /// Anything else worth listing (flattener, focuser, …).
    pub other: Vec<String>,
}

/// A group of identical light frames.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightGroup {
    /// Number of integrated frames.
    pub count: u32,
    /// Exposure per frame, seconds.
    pub exposure_s: f64,
    /// Filter used for this group, if it differs per group.
    pub filter: Option<String>,
    /// Gain / ISO as text (`ISO 800`, `gain 100`).
    pub gain: Option<String>,
}

/// Everything shown on an acquisition card.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcquisitionCard {
    /// Card / image title.
    pub title: String,
    /// Target name (`M 42`).
    pub target: String,
    /// Right ascension, degrees (J2000).
    pub ra_deg: Option<f64>,
    /// Declination, degrees (J2000).
    pub dec_deg: Option<f64>,
    /// Equipment.
    pub gear: Gear,
    /// Light frames, grouped by exposure / filter.
    pub lights: Vec<LightGroup>,
    /// Total integration (seconds); computed from `lights` when absent.
    pub total_integration_s: Option<f64>,
    /// Acquisition dates / nights (ISO dates).
    pub dates: Vec<String>,
    /// Observing site name.
    pub site: Option<String>,
    /// Bortle class of the site.
    pub bortle: Option<u8>,
    /// Total guiding RMS, arcseconds.
    pub guide_rms_arcsec: Option<f64>,
    /// Human-readable processing steps (see [`processing_summary`]).
    pub processing: Vec<String>,
    /// Author / credit line.
    pub author: Option<String>,
    /// Free-form notes.
    pub notes: Option<String>,
}

/// `5h 30m`, `12m 30s`, `45s`.
pub fn format_duration(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        if sec > 0 { format!("{m}m {sec:02}s") } else { format!("{m}m") }
    } else {
        format!("{sec}s")
    }
}

/// `05h 35m 17.3s`.
pub fn format_ra(ra_deg: f64) -> String {
    let t = ra_deg.rem_euclid(360.0) / 15.0 * 3600.0;
    let t = (t * 10.0).round() / 10.0;
    let (h, m) = ((t / 3600.0).floor(), ((t % 3600.0) / 60.0).floor());
    let s = t - h * 3600.0 - m * 60.0;
    format!("{:02}h {:02}m {:04.1}s", h as u32 % 24, m as u32, s)
}

/// `-05° 23′ 28″` (ASCII quotes: `-05° 23' 28"`).
pub fn format_dec(dec_deg: f64) -> String {
    let sign = if dec_deg < 0.0 { '-' } else { '+' };
    let t = (dec_deg.abs() * 3600.0).round() as u64;
    format!("{sign}{:02}° {:02}' {:02}\"", t / 3600, (t % 3600) / 60, t % 60)
}

impl AcquisitionCard {
    /// Total integration: the explicit value, or the sum of the light groups.
    pub fn total_integration(&self) -> f64 {
        self.total_integration_s.unwrap_or_else(|| self.lights.iter().map(|l| l.count as f64 * l.exposure_s).sum())
    }

    /// Total number of light frames.
    pub fn total_frames(&self) -> u32 {
        self.lights.iter().map(|l| l.count).sum()
    }

    fn display_title(&self) -> &str {
        if self.title.is_empty() { &self.target } else { &self.title }
    }

    fn coords_line(&self) -> Option<String> {
        Some(format!("RA {}  Dec {}", format_ra(self.ra_deg?), format_dec(self.dec_deg?)))
    }

    fn light_lines(&self) -> Vec<String> {
        self.lights
            .iter()
            .map(|l| {
                let mut s = format!("{} × {} s", l.count, fmt_num(l.exposure_s, 2));
                let extra: Vec<&str> = [l.filter.as_deref(), l.gain.as_deref()].into_iter().flatten().collect();
                if !extra.is_empty() {
                    s.push_str(&format!(" ({})", extra.join(", ")));
                }
                s
            })
            .collect()
    }

    fn site_line(&self) -> Option<String> {
        match (&self.site, self.bortle) {
            (Some(s), Some(b)) => Some(format!("{s} (Bortle {b})")),
            (Some(s), None) => Some(s.clone()),
            (None, Some(b)) => Some(format!("Bortle {b}")),
            (None, None) => None,
        }
    }

    /// Sections as `(heading, [(label, value)])`, shared by all renderers.
    fn sections(&self) -> Vec<(&'static str, Vec<(String, String)>)> {
        let mut out = Vec::new();
        let g = &self.gear;
        let mut gear: Vec<(String, String)> = [
            ("Camera", &g.camera),
            ("Telescope", &g.telescope),
            ("Mount", &g.mount),
            ("Filter", &g.filter),
            ("Guiding", &g.guiding),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| (k.to_string(), v.clone())))
        .collect();
        gear.extend(g.other.iter().map(|o| ("Other".to_string(), o.clone())));
        if !gear.is_empty() {
            out.push(("Equipment", gear));
        }
        let mut acq: Vec<(String, String)> =
            self.light_lines().into_iter().map(|l| ("Lights".to_string(), l)).collect();
        let total = self.total_integration();
        if total > 0.0 {
            acq.push(("Integration".into(), format_duration(total)));
        }
        if !self.dates.is_empty() {
            let k = if self.dates.len() > 1 { "Nights" } else { "Date" };
            acq.push((k.into(), self.dates.join(", ")));
        }
        if let Some(r) = self.guide_rms_arcsec {
            acq.push(("Guide RMS".into(), format!("{}\"", fmt_num(r, 2))));
        }
        if let Some(s) = self.site_line() {
            acq.push(("Site".into(), s));
        }
        if !acq.is_empty() {
            out.push(("Acquisition", acq));
        }
        if !self.processing.is_empty() {
            let steps = self.processing.iter().enumerate().map(|(i, p)| (format!("{}.", i + 1), p.clone())).collect();
            out.push(("Processing", steps));
        }
        out
    }

    /// `card.json`: the struct plus `schema`, computed `total_integration_s` and `total_frames`.
    pub fn to_json(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Value::Object(m) = &mut v {
            m.insert("schema".into(), Value::String(CARD_SCHEMA.into()));
            m.insert("total_integration_s".into(), serde_json::json!(self.total_integration()));
            m.insert("total_frames".into(), serde_json::json!(self.total_frames()));
        }
        v
    }

    /// `card.md`.
    pub fn to_markdown(&self) -> String {
        let mut s = format!("# {}\n\n", self.display_title());
        if !self.title.is_empty() && !self.target.is_empty() && self.title != self.target {
            s.push_str(&format!("**Target:** {}  \n", self.target));
        }
        if let Some(c) = self.coords_line() {
            s.push_str(&format!("**Coordinates (J2000):** {c}\n"));
        }
        s.push('\n');
        for (heading, rows) in self.sections() {
            s.push_str(&format!("## {heading}\n\n"));
            for (k, v) in rows {
                if heading == "Processing" {
                    s.push_str(&format!("{k} {v}\n"));
                } else {
                    s.push_str(&format!("- **{k}:** {v}\n"));
                }
            }
            s.push('\n');
        }
        if let Some(n) = &self.notes {
            s.push_str(&format!("## Notes\n\n{n}\n\n"));
        }
        if let Some(a) = &self.author {
            s.push_str(&format!("*{a}*\n"));
        }
        s
    }

    /// Lay out the card as styled lines wrapped to `cols` characters.
    fn layout(&self, cols: usize) -> Vec<Line> {
        let mut lines = vec![Line { style: Style::Title, text: self.display_title().to_string() }];
        if !self.title.is_empty() && !self.target.is_empty() && self.title != self.target {
            lines.push(Line { style: Style::Subtitle, text: self.target.clone() });
        }
        if let Some(c) = self.coords_line() {
            lines.push(Line { style: Style::Subtitle, text: c });
        }
        for (heading, rows) in self.sections() {
            lines.push(Line { style: Style::Gap, text: String::new() });
            lines.push(Line { style: Style::Heading, text: heading.to_uppercase() });
            for (k, v) in rows {
                let text = if heading == "Processing" { format!("{k} {v}") } else { format!("{k}: {v}") };
                for (i, w) in wrap(&text, cols).into_iter().enumerate() {
                    lines.push(Line { style: Style::Body, text: if i == 0 { w } else { format!("   {w}") } });
                }
            }
        }
        if let Some(n) = &self.notes {
            lines.push(Line { style: Style::Gap, text: String::new() });
            for w in wrap(n, cols) {
                lines.push(Line { style: Style::Body, text: w });
            }
        }
        lines.push(Line { style: Style::Gap, text: String::new() });
        let footer = match &self.author {
            Some(a) => format!("{a} - made with astro-app"),
            None => "made with astro-app".to_string(),
        };
        lines.push(Line { style: Style::Footer, text: footer });
        lines
    }

    /// `card.svg`, laid out on the same grid as the PNG.
    pub fn to_svg(&self) -> String {
        let geo = CardGeometry::default();
        let lines = self.layout(geo.cols);
        let (w, h, placed) = geo.place(&lines);
        let mut s = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n\
             <rect width=\"100%\" height=\"100%\" rx=\"12\" fill=\"{}\"/>\n\
             <g font-family=\"ui-monospace, 'DejaVu Sans Mono', Consolas, monospace\">\n",
            hex(BG)
        );
        for (line, y, scale) in placed {
            if line.text.is_empty() {
                continue;
            }
            let size = 10 * scale;
            let weight = if matches!(line.style, Style::Title | Style::Heading) { " font-weight=\"bold\"" } else { "" };
            s.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" font-size=\"{size}\" fill=\"{}\"{weight} xml:space=\"preserve\">{}</text>\n",
                geo.margin,
                y + 8 * scale,
                hex(line.style.color()),
                xml_escape(&line.text)
            ));
        }
        s.push_str("</g>\n</svg>\n");
        s
    }

    /// Render the card to a canvas with the bitmap font.
    pub fn render(&self) -> Canvas {
        let geo = CardGeometry::default();
        let lines = self.layout(geo.cols);
        let (w, h, placed) = geo.place(&lines);
        let mut c = Canvas::new(w, h, BG);
        // Accent bar along the left edge.
        c.fill_rect(0, 0, (geo.margin / 3) as i64, h as i64, ACCENT, 1.0);
        for (line, y, scale) in placed {
            c.text(&line.text, geo.margin as i64, y as i64, scale, line.style.color());
        }
        c
    }

    /// `card.png`.
    pub fn render_png(&self) -> Result<Vec<u8>> {
        self.render().encode_png()
    }
}

const BG: Rgb = [16, 20, 26];
const FG: Rgb = [226, 230, 236];
const MUTED: Rgb = [150, 160, 175];
const ACCENT: Rgb = [120, 176, 255];

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Title,
    Subtitle,
    Heading,
    Body,
    Footer,
    Gap,
}

impl Style {
    fn scale(self) -> usize {
        match self {
            Style::Title => 4,
            Style::Gap => 1,
            _ => 2,
        }
    }
    fn color(self) -> Rgb {
        match self {
            Style::Title | Style::Body => FG,
            Style::Subtitle | Style::Footer => MUTED,
            Style::Heading => ACCENT,
            Style::Gap => BG,
        }
    }
}

#[derive(Clone, Debug)]
struct Line {
    style: Style,
    text: String,
}

struct CardGeometry {
    cols: usize,
    margin: usize,
}

impl Default for CardGeometry {
    fn default() -> Self {
        Self { cols: 64, margin: 32 }
    }
}

impl CardGeometry {
    /// Canvas size and `(line, top y, scale)` for each line.
    fn place<'a>(&self, lines: &'a [Line]) -> (usize, usize, Vec<(&'a Line, usize, usize)>) {
        let body_w = self.cols * font::ADVANCE * 2;
        let title_cols = body_w / (font::ADVANCE * 4);
        let mut y = self.margin;
        let mut out = Vec::new();
        let mut width = body_w;
        for l in lines {
            let mut sc = l.style.scale();
            // Long titles fall back to body size instead of overflowing.
            if l.style == Style::Title && l.text.chars().count() > title_cols {
                sc = 3.min(sc).max(2);
            }
            width = width.max(font::text_width(&font::sanitize(&l.text), sc));
            out.push((l, y, sc));
            y += font::LINE_HEIGHT * sc + if l.style == Style::Title { 6 } else { 2 };
        }
        (width + 2 * self.margin, y + self.margin, out)
    }
}

/// Greedy word wrap to `cols` characters (long words are split).
fn wrap(text: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(8);
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        while word.chars().count() > cols {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            let split: String = word.chars().take(cols).collect();
            word = word.chars().skip(cols).collect();
            out.push(split);
        }
        let need = cur.chars().count() + usize::from(!cur.is_empty()) + word.chars().count();
        if need > cols && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Recipe → processing summary
// ---------------------------------------------------------------------------------------------

/// Case-insensitive lookup of a recipe parameter.
fn param<'a>(params: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let m = params.as_object()?;
    keys.iter().find_map(|k| m.iter().find(|(name, _)| name.eq_ignore_ascii_case(k)).map(|(_, v)| v))
}

fn num(params: &Value, keys: &[&str]) -> Option<String> {
    param(params, keys).and_then(Value::as_f64).map(|v| fmt_num(v, 3))
}

fn text(params: &Value, keys: &[&str]) -> Option<String> {
    param(params, keys).and_then(Value::as_str).map(|s| s.replace('_', " "))
}

fn with_details(base: &str, details: Vec<String>) -> String {
    if details.is_empty() { base.to_string() } else { format!("{base} ({})", details.join(", ")) }
}

/// Describe one recipe node (`op` with version suffix, e.g. `background.poly@1`) as text, or
/// `None` for auxiliary nodes (masks) that are not processing steps by themselves.
pub fn describe_op(op: &str, params: &Value) -> Option<String> {
    let name = op.split('@').next().unwrap_or(op);
    let p = params;
    let d = |v: Vec<Option<String>>| v.into_iter().flatten().collect::<Vec<_>>();
    let s = match name {
        "background.poly" => with_details(
            "Background extraction",
            d(vec![Some("polynomial".into()), num(p, &["degree"]).map(|v| format!("degree {v}"))]),
        ),
        "background.rbf" => with_details(
            "Background extraction",
            d(vec![Some("thin-plate spline".into()), num(p, &["smoothing"]).map(|v| format!("smoothing {v}"))]),
        ),
        "stretch.mtf" => with_details(
            "Midtones transfer stretch",
            d(vec![
                num(p, &["shadows"]).map(|v| format!("shadows {v}")),
                num(p, &["midtones"]).map(|v| format!("midtones {v}")),
            ]),
        ),
        "stretch.autostf" => "Automatic screen-transfer stretch".to_string(),
        "stretch.arcsinh" => {
            with_details("Arcsinh stretch", d(vec![num(p, &["stretch", "factor"]).map(|v| format!("factor {v}"))]))
        }
        "stretch.ghs" => with_details(
            "Generalized hyperbolic stretch",
            d(vec![
                num(p, &["D", "d"]).map(|v| format!("D={v}")),
                num(p, &["b"]).map(|v| format!("b={v}")),
                num(p, &["SP", "sp"]).map(|v| format!("SP={v}")),
            ]),
        ),
        "stretch.curves" => "Curves adjustment".to_string(),
        "stretch.levels" => "Levels adjustment".to_string(),
        "denoise.starlet" | "denoise.wavelet" => with_details(
            "Noise reduction",
            d(vec![Some("wavelets".into()), num(p, &["layers"]).map(|v| format!("{v} layers"))]),
        ),
        "deconvolve.rl" => with_details(
            "Deconvolution",
            d(vec![Some("Richardson-Lucy".into()), num(p, &["iterations"]).map(|v| format!("{v} iterations"))]),
        ),
        "color.neutralize" => "Background neutralization".to_string(),
        "color.white_balance_stars" => "Star-based white balance".to_string(),
        "color.pcc" => {
            with_details("Photometric color calibration", d(vec![text(p, &["catalog"]).map(|c| c.to_uppercase())]))
        }
        "color.saturation" => with_details("Saturation", d(vec![num(p, &["amount"]).map(|v| format!("amount {v}"))])),
        "color.scnr" => with_details(
            "SCNR green removal",
            d(vec![text(p, &["method"]), num(p, &["amount"]).map(|v| format!("amount {v}"))]),
        ),
        n if n.starts_with("mask.") => return None,
        other => {
            let (group, rest) = other.split_once('.').unwrap_or(("", other));
            let rest = rest.replace(['_', '.'], " ");
            if group.is_empty() { capitalize(&rest) } else { format!("{}: {rest}", capitalize(group)) }
        }
    };
    Some(s)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Human-readable processing steps from an `astro-app/recipe@1` JSON document, in node order.
/// Masked steps get a ` (masked)` suffix; mask-building nodes are omitted.
pub fn processing_summary(recipe: &Value) -> Result<Vec<String>> {
    if let Some(schema) = recipe.get("schema").and_then(Value::as_str)
        && schema != "astro-app/recipe@1"
    {
        return Err(PublishError::Invalid(format!("unsupported recipe schema {schema}")));
    }
    let nodes = recipe
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| PublishError::Invalid("recipe has no nodes array".into()))?;
    let empty = Value::Object(Default::default());
    let mut out = Vec::new();
    for n in nodes {
        let Some(op) = n.get("op").and_then(Value::as_str) else { continue };
        let params = n.get("params").unwrap_or(&empty);
        if let Some(mut s) = describe_op(op, params) {
            if n.get("mask").is_some_and(|m| !m.is_null()) {
                s.push_str(" (masked)");
            }
            out.push(s);
        }
    }
    Ok(out)
}

/// [`processing_summary`] from JSON text.
pub fn processing_summary_str(recipe_json: &str) -> Result<Vec<String>> {
    processing_summary(&serde_json::from_str(recipe_json)?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample_card() -> AcquisitionCard {
        AcquisitionCard {
            title: "The Orion Nebula".into(),
            target: "M 42".into(),
            ra_deg: Some(83.822083),
            dec_deg: Some(-5.391111),
            gear: Gear {
                camera: Some("Nikon D5600 (unmodified)".into()),
                telescope: Some("Redcat 71 f/4.9".into()),
                mount: Some("Star Adventurer GTi".into()),
                filter: None,
                guiding: Some("30 mm guidescope, PHD2".into()),
                other: vec![],
            },
            lights: vec![
                LightGroup { count: 120, exposure_s: 120.0, filter: None, gain: Some("ISO 800".into()) },
                LightGroup { count: 30, exposure_s: 10.0, filter: None, gain: Some("ISO 200".into()) },
            ],
            total_integration_s: None,
            dates: vec!["2025-12-01".into(), "2025-12-03".into()],
            site: Some("Backyard".into()),
            bortle: Some(5),
            guide_rms_arcsec: Some(0.62),
            processing: vec!["Background extraction (polynomial, degree 2)".into()],
            author: Some("A. Astronomer".into()),
            notes: None,
        }
    }

    #[test]
    fn formatting() {
        assert_eq!(format_duration(14700.0), "4h 05m");
        assert_eq!(format_duration(750.0), "12m 30s");
        assert_eq!(format_duration(42.0), "42s");
        assert_eq!(format_ra(83.822083), "05h 35m 17.3s");
        assert_eq!(format_dec(-5.391111), "-05° 23' 28\"");
        assert_eq!(wrap("aaa bbb ccc", 8), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap("abcdefghijkl", 8), vec!["abcdefgh", "ijkl"]);
    }

    #[test]
    fn card_outputs() {
        let card = sample_card();
        assert_eq!(card.total_integration(), 120.0 * 120.0 + 300.0);
        assert_eq!(card.total_frames(), 150);
        let j = card.to_json();
        assert_eq!(j["schema"], CARD_SCHEMA);
        assert_eq!(j["total_integration_s"], 14700.0);
        let back: AcquisitionCard = serde_json::from_value(j).unwrap();
        assert_eq!(back.target, "M 42");
        let md = card.to_markdown();
        assert!(md.starts_with("# The Orion Nebula"));
        assert!(md.contains("- **Integration:** 4h 05m"));
        assert!(md.contains("1. Background extraction (polynomial, degree 2)"));
        assert!(md.contains("Backyard (Bortle 5)"));
        let svg = card.to_svg();
        assert!(svg.starts_with("<svg") && svg.contains("EQUIPMENT") && svg.contains("120 × 120 s (ISO 800)"));
        let canvas = card.render();
        assert!(canvas.width >= 64 * 12 && canvas.height > 300);
        let lit = canvas.rgb.chunks(3).filter(|p| *p == FG).count();
        assert!(lit > 1000, "{lit}");
        let png = card.render_png().unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }

    #[test]
    fn recipe_summary() {
        let recipe = serde_json::json!({
            "schema": "astro-app/recipe@1",
            "inputs": {"stack": "s.xisf"},
            "nodes": [
                {"id": "bg", "op": "background.poly@1", "in": ["stack"], "params": {"degree": 2}},
                {"id": "m", "op": "mask.luminance@1", "in": ["bg"], "params": {"low": 0.1}},
                {"id": "nr", "op": "denoise.starlet@1", "in": ["bg"], "mask": "m", "params": {"layers": 4}},
                {"id": "st", "op": "stretch.ghs@1", "in": ["nr"], "params": {"D": 6.0, "b": 2.0, "SP": 0.02}},
                {"id": "x", "op": "sharpen.unsharp_mask@2", "in": ["st"], "params": {}}
            ],
            "output": "x"
        });
        let s = processing_summary(&recipe).unwrap();
        assert_eq!(
            s,
            vec![
                "Background extraction (polynomial, degree 2)",
                "Noise reduction (wavelets, 4 layers) (masked)",
                "Generalized hyperbolic stretch (D=6, b=2, SP=0.02)",
                "Sharpen: unsharp mask",
            ]
        );
        assert!(processing_summary(&serde_json::json!({"schema": "other@1", "nodes": []})).is_err());
        assert!(processing_summary_str("{\"nodes\": 3}").is_err());
    }
}
