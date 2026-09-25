//! Tile sources: reading TileJSON and turning tile ids into URLs and cache keys.

use serde::Deserialize;

use crate::cache::CacheKey;

/// A source with its tile URLs known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// URL templates with `{z}`, `{x}` and `{y}`, used in turn by tile position (hosts spread load over mirrors).
    pub templates: Vec<String>,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// TMS row order (y counted from the south).
    pub tms: bool,
    /// Names the tileset build in cache keys, so a new build never mixes with the old one.
    pub version: String,
    pub attribution: Option<String>,
}

#[derive(Deserialize)]
struct TileJson {
    tiles: Vec<String>,
    #[serde(default)]
    minzoom: Option<f64>,
    #[serde(default)]
    maxzoom: Option<f64>,
    #[serde(default)]
    scheme: Option<String>,
    #[serde(default)]
    attribution: Option<String>,
}

impl Resolved {
    /// A source from URL templates (at least one).
    pub fn from_templates(templates: Vec<String>, min_zoom: u8, max_zoom: u8) -> Self {
        let max_zoom = max_zoom.min(30);
        Self {
            version: version_of(&templates.join("\n")),
            templates,
            min_zoom: min_zoom.min(max_zoom),
            max_zoom,
            tms: false,
            attribution: None,
        }
    }

    /// Reads a TileJSON document.
    pub fn from_tilejson(bytes: &[u8]) -> Result<Self, String> {
        let json: TileJson = serde_json::from_slice(bytes).map_err(|e| format!("bad TileJSON: {e}"))?;
        let templates: Vec<String> =
            json.tiles.into_iter().filter(|t| t.starts_with("http://") || t.starts_with("https://")).collect();
        if templates.is_empty() {
            return Err("TileJSON has no http(s) tile URL".into());
        }
        let zoom =
            |z: Option<f64>, default: u8| z.filter(|z| z.is_finite()).map_or(default, |z| z.clamp(0.0, 30.0) as u8);
        let mut resolved = Self::from_templates(templates, zoom(json.minzoom, 0), zoom(json.maxzoom, 22));
        resolved.tms = json.scheme.as_deref() == Some("tms");
        resolved.attribution = json.attribution.filter(|a| !a.is_empty());
        Ok(resolved)
    }

    /// Applies a style's zoom-range overrides (a TileJSON's range otherwise).
    pub fn with_zoom_range(mut self, min_zoom: Option<u8>, max_zoom: Option<u8>) -> Self {
        self.max_zoom = max_zoom.unwrap_or(self.max_zoom).min(30);
        self.min_zoom = min_zoom.unwrap_or(self.min_zoom).min(self.max_zoom);
        self
    }

    /// The URL of tile `z/x/y` (XYZ numbering).
    pub fn url(&self, z: u8, x: u32, y: u32) -> String {
        let y = if self.tms { (1u32 << z).wrapping_sub(1).wrapping_sub(y) } else { y };
        let template = &self.templates[(x.wrapping_add(y) as usize) % self.templates.len()];
        template.replace("{z}", &z.to_string()).replace("{x}", &x.to_string()).replace("{y}", &y.to_string())
    }

    /// The cache key of tile `z/x/y` of source `source`.
    pub fn cache_key(&self, source: &str, z: u8, x: u32, y: u32) -> CacheKey {
        CacheKey { source: source.to_owned(), version: self.version.clone(), z, x, y }
    }
}

/// A short, stable name for a tileset build: FNV-1a of its URL template (builds are versioned in their URLs).
fn version_of(template: &str) -> String {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for byte in template.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    format!("{hash:016x}")
}

/// The cache key a source's TileJSON is stored under. The day number in the version makes it refresh daily, and the
/// loader falls back to an older day's copy when offline.
pub(crate) fn tilejson_key(source: &str, now_unix_s: u64) -> CacheKey {
    CacheKey { source: source.to_owned(), version: format!("tilejson-{}", now_unix_s / 86_400), z: 0, x: 0, y: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENFREEMAP: &str = r#"{"tilejson":"3.0.0","tiles":["https://tiles.openfreemap.org/planet/20250910_001001_pt/{z}/{x}/{y}.pbf"],
        "minzoom":0,"maxzoom":14,"attribution":"© OpenMapTiles © OpenStreetMap contributors","vector_layers":[]}"#;

    #[test]
    fn reads_tilejson() {
        let r = Resolved::from_tilejson(OPENFREEMAP.as_bytes()).unwrap();
        assert_eq!((r.min_zoom, r.max_zoom, r.tms), (0, 14, false));
        assert_eq!(r.url(14, 2608, 5859), "https://tiles.openfreemap.org/planet/20250910_001001_pt/14/2608/5859.pbf");
        assert_eq!(r.attribution.as_deref(), Some("© OpenMapTiles © OpenStreetMap contributors"));
        assert_eq!(r.version.len(), 16);
    }

    #[test]
    fn versions_follow_the_build() {
        let t = |s: &str| vec![s.to_owned()];
        let a = Resolved::from_templates(t("https://t/a/{z}/{x}/{y}"), 0, 14);
        let b = Resolved::from_templates(t("https://t/b/{z}/{x}/{y}"), 0, 14);
        assert_ne!(a.version, b.version);
        assert_eq!(a.version, Resolved::from_templates(t("https://t/a/{z}/{x}/{y}"), 0, 14).version);
    }

    #[test]
    fn mirrors_share_the_load_and_styles_override_zooms() {
        let r = Resolved::from_templates(vec!["https://a/{z}/{x}/{y}".into(), "https://b/{z}/{x}/{y}".into()], 0, 14);
        assert_eq!(r.url(3, 1, 1), "https://a/3/1/1");
        assert_eq!(r.url(3, 1, 2), "https://b/3/1/2");
        let r = r.with_zoom_range(Some(4), Some(12));
        assert_eq!((r.min_zoom, r.max_zoom), (4, 12));
        let r = r.with_zoom_range(Some(20), None);
        assert_eq!((r.min_zoom, r.max_zoom), (12, 12), "min never passes max");
    }

    #[test]
    fn tms_rows_flip() {
        let json = br#"{"tiles":["https://t/{z}/{x}/{y}"],"scheme":"tms"}"#;
        let r = Resolved::from_tilejson(json).unwrap();
        assert_eq!(r.url(2, 1, 0), "https://t/2/1/3");
        assert_eq!((r.min_zoom, r.max_zoom), (0, 22));
    }

    #[test]
    fn rejects_bad_tilejson() {
        assert!(Resolved::from_tilejson(b"not json").is_err());
        assert!(Resolved::from_tilejson(br#"{"tiles":[]}"#).is_err());
        assert!(Resolved::from_tilejson(br#"{"tiles":["file:///etc/passwd"]}"#).is_err());
        let r = Resolved::from_tilejson(br#"{"tiles":["https://t/{z}/{x}/{y}"],"minzoom":-3,"maxzoom":1e9}"#).unwrap();
        assert_eq!((r.min_zoom, r.max_zoom), (0, 30));
    }

    #[test]
    fn tilejson_refreshes_daily() {
        assert_eq!(tilejson_key("s", 86_400 * 5 + 10).version, "tilejson-5");
        assert_ne!(tilejson_key("s", 86_400 * 5).version, tilejson_key("s", 86_400 * 6).version);
    }
}
