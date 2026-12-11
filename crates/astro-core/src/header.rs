//! Ordered FITS-style keyword list.
//!
//! Structural keywords (`SIMPLE`, `BITPIX`, `NAXISn`, `BZERO`, `BSCALE`, `EXTEND`, `END`)
//! are owned by the file writers and never stored here.

use serde::Serialize;

/// A keyword value.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum HeaderValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

impl HeaderValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(v) => Some(*v as f64),
            Self::Float(v) => Some(*v),
            Self::Str(s) => s.trim().parse().ok(),
            Self::Bool(_) => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Float(v) if v.fract() == 0.0 && v.abs() < 9.0e15 => Some(*v as i64),
            Self::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

impl From<bool> for HeaderValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<i64> for HeaderValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<i32> for HeaderValue {
    fn from(v: i32) -> Self {
        Self::Int(v.into())
    }
}
impl From<u32> for HeaderValue {
    fn from(v: u32) -> Self {
        Self::Int(v.into())
    }
}
impl From<f64> for HeaderValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}
impl From<&str> for HeaderValue {
    fn from(v: &str) -> Self {
        Self::Str(v.to_owned())
    }
}
impl From<String> for HeaderValue {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}

/// One header card. Commentary cards (`HISTORY`, `COMMENT`, blank key) have no value
/// and carry their text in `comment`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Card {
    pub key: String,
    pub value: Option<HeaderValue>,
    pub comment: Option<String>,
}

impl Card {
    pub fn new(key: &str, value: impl Into<HeaderValue>, comment: Option<&str>) -> Self {
        Self { key: normalize_key(key), value: Some(value.into()), comment: comment.map(str::to_owned) }
    }

    pub fn commentary(key: &str, text: &str) -> Self {
        Self { key: normalize_key(key), value: None, comment: Some(text.to_owned()) }
    }

    pub fn is_commentary(&self) -> bool {
        self.value.is_none()
    }
}

/// Keywords the file writers generate themselves.
pub const STRUCTURAL_KEYS: &[&str] = &[
    "SIMPLE", "BITPIX", "NAXIS", "NAXIS1", "NAXIS2", "NAXIS3", "EXTEND", "BZERO", "BSCALE", "END", "XTENSION",
    "PCOUNT", "GCOUNT", "ROWORDER",
];

pub fn is_structural(key: &str) -> bool {
    STRUCTURAL_KEYS.contains(&key)
}

fn normalize_key(key: &str) -> String {
    key.trim().to_ascii_uppercase()
}

/// Ordered list of cards. Lookups are case-insensitive and return the first match.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Header {
    cards: Vec<Card>,
}

impl Header {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    pub fn len(&self) -> usize {
        self.cards.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// Append a card as-is (duplicates allowed). Used by file parsers.
    pub fn push(&mut self, card: Card) {
        self.cards.push(card);
    }

    pub fn get(&self, key: &str) -> Option<&HeaderValue> {
        let key = normalize_key(key);
        self.cards.iter().find(|c| c.key == key && c.value.is_some()).and_then(|c| c.value.as_ref())
    }

    /// First value found among `keys`, in order (keyword aliases).
    pub fn get_any(&self, keys: &[&str]) -> Option<&HeaderValue> {
        keys.iter().find_map(|k| self.get(k))
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(HeaderValue::as_str)
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(HeaderValue::as_f64)
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(HeaderValue::as_i64)
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(HeaderValue::as_bool)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Set a keyword: replaces the first existing card with this key, else appends.
    pub fn set(&mut self, key: &str, value: impl Into<HeaderValue>, comment: Option<&str>) {
        let card = Card::new(key, value, comment);
        match self.cards.iter_mut().find(|c| c.key == card.key && c.value.is_some()) {
            Some(existing) => {
                existing.value = card.value;
                if card.comment.is_some() {
                    existing.comment = card.comment;
                }
            }
            None => self.cards.push(card),
        }
    }

    /// Remove every card with this key.
    pub fn remove(&mut self, key: &str) {
        let key = normalize_key(key);
        self.cards.retain(|c| c.key != key);
    }

    pub fn add_history(&mut self, text: &str) {
        self.cards.push(Card::commentary("HISTORY", text));
    }

    pub fn add_comment(&mut self, text: &str) {
        self.cards.push(Card::commentary("COMMENT", text));
    }

    pub fn history(&self) -> impl Iterator<Item = &str> {
        self.cards.iter().filter(|c| c.key == "HISTORY").filter_map(|c| c.comment.as_deref())
    }

    /// Copy every non-structural card from `other`, replacing keys that already exist.
    pub fn merge(&mut self, other: &Header) {
        for card in &other.cards {
            if is_structural(&card.key) {
                continue;
            }
            match &card.value {
                Some(v) => self.set(&card.key, v.clone(), card.comment.as_deref()),
                None => self.cards.push(card.clone()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_replaces_and_lookup_is_case_insensitive() {
        let mut h = Header::new();
        h.set("object", "M42", Some("target"));
        h.set("OBJECT", "M43", None);
        assert_eq!(h.len(), 1);
        assert_eq!(h.get_str("Object"), Some("M43"));
        assert_eq!(h.cards()[0].comment.as_deref(), Some("target"));
    }

    #[test]
    fn aliases_and_conversions() {
        let mut h = Header::new();
        h.set("EXPOSURE", 120.0, None);
        h.set("ISO", "800", None);
        assert_eq!(h.get_any(&["EXPTIME", "EXPOSURE"]).and_then(HeaderValue::as_f64), Some(120.0));
        assert_eq!(h.get_i64("ISO"), Some(800));
    }

    #[test]
    fn history_is_kept_in_order() {
        let mut h = Header::new();
        h.add_history("one");
        h.add_history("two");
        assert_eq!(h.history().collect::<Vec<_>>(), ["one", "two"]);
        assert!(h.get("HISTORY").is_none());
    }
}
