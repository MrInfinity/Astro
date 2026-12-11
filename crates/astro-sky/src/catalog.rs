//! Deep-sky object catalog: reader for the OpenNGC CSV format, name/alias search and cone search.
//!
//! OpenNGC (<https://github.com/mattiaverga/OpenNGC>) is a semicolon-separated table of NGC/IC
//! objects (`NGC.csv`) plus an addendum of other popular objects (`addendum.csv`) with the
//! columns `Name;Type;RA;Dec;Const;MajAx;MinAx;PosAng;B-Mag;V-Mag;…;M;NGC;IC;…;Identifiers;
//! Common names;…`. The header row is read to locate the columns, so column additions or
//! re-ordering in newer releases do not break the reader; only `Name`, `RA` and `Dec` are required.
//!
//! **Licensing:** OpenNGC is distributed under CC-BY-SA-4.0. This crate does *not* bundle it:
//! the user points the app at their own copy, which is loaded at run time. Bundling it with the
//! app (DESIGN §9) is a separate licensing decision (attribution and share-alike apply to the
//! data, not to this code). The test fixture is a handful of hand-written rows with basic public
//! facts (positions and names), not copied catalog rows.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::coords::{Equatorial, angular_separation_deg};

/// Errors from reading a catalog.
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    /// I/O failure.
    #[error("catalog I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The header row is missing a required column.
    #[error("catalog header is missing the required column {0:?}")]
    MissingColumn(&'static str),
    /// The file is empty.
    #[error("catalog is empty")]
    Empty,
}

/// OpenNGC object type codes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectType {
    /// `*` single star.
    Star,
    /// `**` double star.
    DoubleStar,
    /// `*Ass` association of stars.
    StellarAssociation,
    /// `OCl` open cluster.
    OpenCluster,
    /// `GCl` globular cluster.
    GlobularCluster,
    /// `Cl+N` star cluster with nebula.
    ClusterWithNebula,
    /// `G` galaxy.
    Galaxy,
    /// `GPair` galaxy pair.
    GalaxyPair,
    /// `GTrpl` galaxy triplet.
    GalaxyTriplet,
    /// `GGroup` group of galaxies.
    GalaxyGroup,
    /// `PN` planetary nebula.
    PlanetaryNebula,
    /// `HII` HII ionized region.
    HiiRegion,
    /// `DrkN` dark nebula.
    DarkNebula,
    /// `EmN` emission nebula.
    EmissionNebula,
    /// `Neb` nebula.
    Nebula,
    /// `RfN` reflection nebula.
    ReflectionNebula,
    /// `SNR` supernova remnant.
    SupernovaRemnant,
    /// `Nova` nova star.
    Nova,
    /// `NonEx` non-existent object.
    NonExistent,
    /// `Dup` duplicated entry (see the NGC/IC/M cross-identification columns).
    Duplicate,
    /// Anything else, verbatim.
    Other(String),
}

impl ObjectType {
    /// Parse an OpenNGC type code.
    pub fn from_code(code: &str) -> Self {
        match code.trim() {
            "*" => Self::Star,
            "**" => Self::DoubleStar,
            "*Ass" => Self::StellarAssociation,
            "OCl" => Self::OpenCluster,
            "GCl" => Self::GlobularCluster,
            "Cl+N" => Self::ClusterWithNebula,
            "G" => Self::Galaxy,
            "GPair" => Self::GalaxyPair,
            "GTrpl" => Self::GalaxyTriplet,
            "GGroup" => Self::GalaxyGroup,
            "PN" => Self::PlanetaryNebula,
            "HII" => Self::HiiRegion,
            "DrkN" => Self::DarkNebula,
            "EmN" => Self::EmissionNebula,
            "Neb" => Self::Nebula,
            "RfN" => Self::ReflectionNebula,
            "SNR" => Self::SupernovaRemnant,
            "Nova" => Self::Nova,
            "NonEx" => Self::NonExistent,
            "Dup" => Self::Duplicate,
            other => Self::Other(other.to_string()),
        }
    }
}

/// One catalog object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogObject {
    /// Primary designation as in the catalog (e.g. `NGC1976`).
    pub name: String,
    /// Object type.
    pub kind: ObjectType,
    /// J2000 position.
    pub position: Equatorial,
    /// Constellation abbreviation.
    pub constellation: Option<String>,
    /// Major axis, arcminutes.
    pub major_axis_arcmin: Option<f64>,
    /// Minor axis, arcminutes.
    pub minor_axis_arcmin: Option<f64>,
    /// Position angle of the major axis, degrees.
    pub position_angle_deg: Option<f64>,
    /// B magnitude.
    pub b_mag: Option<f64>,
    /// V magnitude.
    pub v_mag: Option<f64>,
    /// Surface brightness, mag/arcsec² (galaxies).
    pub surface_brightness: Option<f64>,
    /// Messier number.
    pub messier: Option<u32>,
    /// Cross-identifications and other names (`NGC 1982`, `LBN 974`, duplicate entries, …).
    pub aliases: Vec<String>,
    /// Common names (`Orion Nebula`, …).
    pub common_names: Vec<String>,
}

impl CatalogObject {
    /// Display label: `M 42 (NGC 1976) — Orion Nebula`-style.
    pub fn label(&self) -> String {
        let main = pretty_designation(&self.name);
        let mut s = match self.messier {
            Some(m) => format!("M {m} ({main})"),
            None => main,
        };
        if let Some(c) = self.common_names.first() {
            s.push_str(" — ");
            s.push_str(c);
        }
        s
    }
}

/// Normalize a designation or name for lookups: upper-case alphanumerics only, with
/// `MESSIER`→`M` and leading zeros removed from the number of M/NGC/IC designations
/// (`"NGC 0224"`, `"ngc224"` → `"NGC224"`; `"M 042"`, `"Messier 42"` → `"M42"`).
pub fn normalize_name(s: &str) -> String {
    let flat: String = s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_uppercase).collect();
    for (prefix, canon) in [("MESSIER", "M"), ("NGC", "NGC"), ("IC", "IC"), ("M", "M")] {
        if let Some(rest) = flat.strip_prefix(prefix)
            && rest.starts_with(|c: char| c.is_ascii_digit())
        {
            let digits_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            let number = rest[..digits_end].trim_start_matches('0');
            let number = if number.is_empty() { "0" } else { number };
            return format!("{canon}{number}{}", &rest[digits_end..]);
        }
    }
    flat
}

/// `NGC0224` → `NGC 224`, `IC0434` → `IC 434`; other names unchanged.
fn pretty_designation(name: &str) -> String {
    let n = normalize_name(name);
    for p in ["NGC", "IC"] {
        if let Some(rest) = n.strip_prefix(p)
            && rest.starts_with(|c: char| c.is_ascii_digit())
        {
            return format!("{p} {rest}");
        }
    }
    name.to_string()
}

/// A loaded catalog with a name index.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    objects: Vec<CatalogObject>,
    index: HashMap<String, Vec<usize>>,
}

/// Column positions resolved from the header.
struct Columns {
    name: usize,
    kind: Option<usize>,
    ra: usize,
    dec: usize,
    constellation: Option<usize>,
    major: Option<usize>,
    minor: Option<usize>,
    pa: Option<usize>,
    b_mag: Option<usize>,
    v_mag: Option<usize>,
    surf_br: Option<usize>,
    messier: Option<usize>,
    ngc: Option<usize>,
    ic: Option<usize>,
    identifiers: Option<usize>,
    common: Option<usize>,
}

impl Columns {
    fn from_header(header: &str) -> Result<Self, CatalogError> {
        let cols: Vec<String> =
            header.split(';').map(|c| c.trim().trim_start_matches('\u{feff}').to_ascii_lowercase()).collect();
        let find = |names: &[&str]| cols.iter().position(|c| names.contains(&c.as_str()));
        Ok(Self {
            name: find(&["name"]).ok_or(CatalogError::MissingColumn("Name"))?,
            kind: find(&["type"]),
            ra: find(&["ra"]).ok_or(CatalogError::MissingColumn("RA"))?,
            dec: find(&["dec"]).ok_or(CatalogError::MissingColumn("Dec"))?,
            constellation: find(&["const"]),
            major: find(&["majax"]),
            minor: find(&["minax"]),
            pa: find(&["posang"]),
            b_mag: find(&["b-mag"]),
            v_mag: find(&["v-mag"]),
            surf_br: find(&["surfbr"]),
            messier: find(&["m"]),
            ngc: find(&["ngc"]),
            ic: find(&["ic"]),
            identifiers: find(&["identifiers"]),
            common: find(&["common names"]),
        })
    }
}

/// A parsed row before duplicate resolution.
struct Row {
    object: Option<CatalogObject>,
    name: String,
    is_dup: bool,
    /// Cross-identifications given in the M/NGC/IC columns (normalized designations).
    cross_ids: Vec<String>,
}

fn field<'a>(fields: &[&'a str], idx: Option<usize>) -> Option<&'a str> {
    idx.and_then(|i| fields.get(i)).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn number(fields: &[&str], idx: Option<usize>) -> Option<f64> {
    field(fields, idx).and_then(|s| s.parse().ok())
}

fn split_list(s: Option<&str>) -> Vec<String> {
    s.map(|s| s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect()).unwrap_or_default()
}

fn parse_row(line: &str, c: &Columns) -> Option<Row> {
    let f: Vec<&str> = line.split(';').collect();
    let name = field(&f, Some(c.name))?.to_string();
    let kind = field(&f, c.kind).map(ObjectType::from_code).unwrap_or(ObjectType::Other(String::new()));
    let is_dup = kind == ObjectType::Duplicate;
    let messier = field(&f, c.messier).and_then(|s| s.parse::<u32>().ok());
    let mut cross_ids = Vec::new();
    if let Some(m) = messier {
        cross_ids.push(format!("M{m}"));
    }
    // NGC/IC columns may hold several comma-separated numbers ("1982" or "0224,…").
    for (col, prefix) in [(c.ngc, "NGC"), (c.ic, "IC")] {
        for id in split_list(field(&f, col)) {
            cross_ids.push(normalize_name(&format!("{prefix}{id}")));
        }
    }
    let position = match (
        field(&f, Some(c.ra)).and_then(astro_core::angle::parse_ra_hms),
        field(&f, Some(c.dec)).and_then(astro_core::angle::parse_dec_dms),
    ) {
        (Some(ra), Some(dec)) => Some(Equatorial::new(ra, dec)),
        _ => None,
    };
    let object = position.map(|position| {
        let mut aliases: Vec<String> = cross_ids
            .iter()
            .filter(|id| !id.starts_with('M'))
            .map(|id| pretty_designation(id))
            .filter(|id| normalize_name(id) != normalize_name(&name))
            .collect();
        aliases.extend(split_list(field(&f, c.identifiers)));
        CatalogObject {
            name: name.clone(),
            kind: kind.clone(),
            position,
            constellation: field(&f, c.constellation).map(String::from),
            major_axis_arcmin: number(&f, c.major),
            minor_axis_arcmin: number(&f, c.minor),
            position_angle_deg: number(&f, c.pa),
            b_mag: number(&f, c.b_mag),
            v_mag: number(&f, c.v_mag),
            surface_brightness: number(&f, c.surf_br),
            messier,
            aliases,
            common_names: split_list(field(&f, c.common)),
        }
    });
    Some(Row { object, name, is_dup, cross_ids })
}

impl Catalog {
    /// Parse an OpenNGC-format CSV from a string.
    pub fn parse_str(text: &str) -> Result<Self, CatalogError> {
        let mut cat = Self::default();
        cat.add_str(text)?;
        Ok(cat)
    }

    /// Read an OpenNGC-format CSV.
    pub fn from_reader(mut r: impl Read) -> Result<Self, CatalogError> {
        let mut s = String::new();
        r.read_to_string(&mut s)?;
        Self::parse_str(&s)
    }

    /// Read an OpenNGC-format CSV file (e.g. `NGC.csv`).
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, CatalogError> {
        Self::parse_str(&std::fs::read_to_string(path)?)
    }

    /// Append another OpenNGC-format table (e.g. `addendum.csv`) to this catalog.
    pub fn add_str(&mut self, text: &str) -> Result<(), CatalogError> {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header = lines.next().ok_or(CatalogError::Empty)?;
        let cols = Columns::from_header(header)?;
        let rows: Vec<Row> = lines.filter_map(|l| parse_row(l, &cols)).collect();
        for row in &rows {
            if let Some(obj) = &row.object
                && !row.is_dup
            {
                self.objects.push(obj.clone());
            }
        }
        // Rows marked "Dup" (or lacking coordinates) point at the real object through their
        // M/NGC/IC columns: register their names as aliases of that object.
        for row in rows.iter().filter(|r| r.is_dup || r.object.is_none()) {
            let target = row.cross_ids.iter().find_map(|id| {
                self.objects.iter().position(|o| {
                    normalize_name(&o.name) == *id || o.messier.map(|m| format!("M{m}")) == Some(id.clone())
                })
            });
            if let Some(t) = target {
                let alias = pretty_designation(&row.name);
                if !self.objects[t].aliases.contains(&alias) {
                    self.objects[t].aliases.push(alias);
                }
            }
        }
        // Rebuild the index (duplicates may have touched older objects).
        self.rebuild_index();
        Ok(())
    }

    fn rebuild_index(&mut self) {
        self.index.clear();
        for (i, o) in self.objects.iter().enumerate() {
            let mut keys = vec![normalize_name(&o.name)];
            if let Some(m) = o.messier {
                keys.push(format!("M{m}"));
            }
            keys.extend(o.aliases.iter().map(|a| normalize_name(a)));
            keys.extend(o.common_names.iter().map(|a| normalize_name(a)));
            keys.sort();
            keys.dedup();
            for k in keys {
                self.index.entry(k).or_default().push(i);
            }
        }
    }

    /// Number of objects (duplicates folded into their target).
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    /// `true` if the catalog has no objects.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// All objects.
    pub fn objects(&self) -> &[CatalogObject] {
        &self.objects
    }

    /// Exact lookup by designation, alias or common name, ignoring case, spaces, punctuation and
    /// leading zeros (`"M42"`, `"m 42"`, `"NGC 1976"`, `"orion nebula"`).
    pub fn find(&self, name: &str) -> Option<&CatalogObject> {
        self.index.get(&normalize_name(name)).and_then(|v| v.first()).map(|&i| &self.objects[i])
    }

    /// Search by name: exact matches first, then names starting with the query, then names
    /// containing it (common names and aliases included). At most `limit` results.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&CatalogObject> {
        let q = normalize_name(query);
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut ranked: Vec<(u8, usize, &String)> = Vec::new();
        for (key, ids) in &self.index {
            let rank = if *key == q {
                0
            } else if key.starts_with(&q) {
                1
            } else if key.contains(&q) {
                2
            } else {
                continue;
            };
            for &i in ids {
                ranked.push((rank, i, key));
            }
        }
        // Rank, then shorter keys (closer matches), then catalog order.
        ranked.sort_by_key(|&(rank, i, key)| (rank, key.len(), i));
        let mut seen = std::collections::HashSet::new();
        ranked.into_iter().filter(|(_, i, _)| seen.insert(*i)).take(limit).map(|(_, i, _)| &self.objects[i]).collect()
    }

    /// Objects within `radius_deg` of `center` (J2000), nearest first, with their separations.
    pub fn cone(&self, center: Equatorial, radius_deg: f64) -> Vec<(&CatalogObject, f64)> {
        let mut out: Vec<(&CatalogObject, f64)> = self
            .objects
            .iter()
            // Cheap declination prefilter before the trigonometric separation.
            .filter(|o| (o.position.dec_deg - center.dec_deg).abs() <= radius_deg)
            .map(|o| (o, angular_separation_deg(center, o.position)))
            .filter(|&(_, d)| d <= radius_deg)
            .collect();
        out.sort_by(|a, b| a.1.total_cmp(&b.1));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/openngc_sample.csv");

    #[test]
    fn normalization() {
        assert_eq!(normalize_name("NGC 0224"), "NGC224");
        assert_eq!(normalize_name("ngc224"), "NGC224");
        assert_eq!(normalize_name("M 042"), "M42");
        assert_eq!(normalize_name("Messier 42"), "M42");
        assert_eq!(normalize_name("IC 0434"), "IC434");
        assert_eq!(normalize_name("NGC 5194A"), "NGC5194A");
        assert_eq!(normalize_name("Orion Nebula"), "ORIONNEBULA");
        assert_eq!(normalize_name("Mira"), "MIRA");
        assert_eq!(pretty_designation("NGC0224"), "NGC 224");
    }

    #[test]
    fn reads_fixture_and_finds_by_any_name() {
        let cat = Catalog::parse_str(FIXTURE).unwrap();
        // 6 rows, one of them a duplicate entry folded into its target.
        assert_eq!(cat.len(), 5);
        let m42 = cat.find("M42").unwrap();
        assert_eq!(m42.name, "NGC1976");
        assert_eq!(m42.kind, ObjectType::ClusterWithNebula);
        assert_eq!(m42.messier, Some(42));
        assert!((m42.position.ra_deg - 83.818_75).abs() < 1e-4, "{:?}", m42.position);
        assert!((m42.position.dec_deg + 5.389_72).abs() < 1e-4);
        assert_eq!(m42.constellation.as_deref(), Some("Ori"));
        assert_eq!(m42.major_axis_arcmin, Some(90.0));
        for q in ["m 42", "M042", "Messier 42", "NGC 1976", "ngc1976", "orion nebula", "Great Orion Nebula", "NGC 9999"]
        {
            assert_eq!(cat.find(q).map(|o| o.name.as_str()), Some("NGC1976"), "{q}");
        }
        assert_eq!(cat.find("Andromeda Galaxy").unwrap().messier, Some(31));
        assert_eq!(cat.find("NGC 224").unwrap().kind, ObjectType::Galaxy);
        assert_eq!(cat.find("North America Nebula").unwrap().messier, None);
        assert!(cat.find("M 99").is_none());
        assert_eq!(m42.label(), "M 42 (NGC 1976) — Great Orion Nebula");
    }

    #[test]
    fn search_and_cone() {
        let cat = Catalog::parse_str(FIXTURE).unwrap();
        let hits = cat.search("nebula", 10);
        let names: Vec<&str> = hits.iter().map(|o| o.name.as_str()).collect();
        assert!(names.contains(&"NGC1976") && names.contains(&"NGC7000"), "{names:?}");
        assert_eq!(cat.search("M3", 10).first().unwrap().messier, Some(31), "prefix of M31");
        assert_eq!(cat.search("whirl", 1)[0].messier, Some(51));
        assert!(cat.search("", 10).is_empty());
        // Cone of 3° around M42 finds only M42; 50° around M31 finds M31 then NGC 7000.
        let m42 = cat.find("M42").unwrap().position;
        let c = cat.cone(m42, 3.0);
        assert_eq!(c.len(), 1);
        assert!(c[0].1 < 1e-9);
        let m31 = cat.find("M31").unwrap().position;
        let c = cat.cone(m31, 50.0);
        assert_eq!(c.iter().map(|(o, _)| o.name.as_str()).collect::<Vec<_>>(), ["NGC0224", "NGC7000"]);
    }

    #[test]
    fn header_mapping_is_robust() {
        // Columns in another order, extra columns, missing optional ones.
        let csv = "Foo;Dec;Name;RA;Common names\nx;+41:16:09;NGC0224;00:42:44.3;Andromeda Galaxy\n";
        let cat = Catalog::parse_str(csv).unwrap();
        assert_eq!(cat.find("andromeda galaxy").unwrap().name, "NGC0224");
        assert!(matches!(Catalog::parse_str("Name;Dec\n"), Err(CatalogError::MissingColumn("RA"))));
        assert!(matches!(Catalog::parse_str(""), Err(CatalogError::Empty)));
    }
}
