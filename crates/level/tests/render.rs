//! Render tests (docs/PLAN.md §7). Each folder in `tests/render/` is a case: a style, a camera and the picture they
//! should give. A case runs through the whole engine, headless on WARP with the OpenMapTiles fixtures (downtown
//! Portland), as a map on screen would, and its snapshot is compared with the expected picture within a tolerance.
//!
//! A case folder holds `case.json` ([`Case`]), `style.jsonc` (unless the case uses a built-in style) and
//! `expected.png`. A failing case writes what it drew and a diff (differing pixels red) under Cargo's test temp folder.
//!
//! ```text
//! cargo test -p level --test render                  every case
//! cargo test -p level --test render -- lines        cases whose name contains "lines"
//! cargo test -p level --test render -- --bless      accept what the cases draw now as expected
//! ```

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use level::{Camera, Image, LngLat, Location, MapStyle, PuckStyle, VectorIcon, VectorPath, VectorStroke};
use serde::Deserialize;
use support::{Fixtures, builtin_style, engine, repo, save_png};

/// How long a case may take to load everything in view.
const TIMEOUT: Duration = Duration::from_secs(60);
/// How long a case with failing tiles waits before its picture is taken (they never load).
const SETTLE: Duration = Duration::from_secs(3);

/// A case's `case.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    /// What the case shows, for whoever looks at a failure.
    description: String,
    /// The style file, relative to the case folder (another case's, to show it differently).
    #[serde(default = "Case::default_style")]
    style: String,
    /// A built-in style (`styles/<name>.jsonc`, its TileJSON source pointed at the fixtures) in place of the file.
    #[serde(default)]
    builtin: Option<String>,
    /// The theme to show the style in.
    #[serde(default)]
    theme: Option<String>,
    /// The language labels show (`localized_name()`).
    #[serde(default)]
    language: Option<String>,
    /// Icons the case registers, by name.
    #[serde(default)]
    icons: std::collections::BTreeMap<String, CaseIcon>,
    /// The location puck, shown at once.
    #[serde(default)]
    location: Option<CaseLocation>,
    /// How the puck looks, if not Level's default.
    #[serde(default)]
    puck: Option<CasePuck>,
    /// The camera looks at `[lng, lat]`, or at the north-west corner of tile `[z, x, y]`.
    #[serde(default)]
    center: Option<[f64; 2]>,
    #[serde(default)]
    tile_corner: Option<[u32; 3]>,
    zoom: f64,
    #[serde(default)]
    bearing: f64,
    #[serde(default)]
    pitch: f64,
    /// Physical px.
    #[serde(default = "Case::default_size")]
    size: [u32; 2],
    #[serde(default = "Case::default_pixel_ratio")]
    pixel_ratio: f32,
    /// Fixture tiles (`z/x/y`) whose requests fail: the map draws what it has in their place.
    #[serde(default)]
    failing: Vec<String>,
    /// How far a channel may be off before a pixel counts as different.
    #[serde(default = "Case::default_tolerance")]
    tolerance: u8,
    /// The share of pixels that may differ.
    #[serde(default = "Case::default_allowed")]
    allowed: f64,
}

/// An icon a case registers: SVG path data, as `Engine::add_vector_icon` takes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseIcon {
    /// `[width, height]` in dp.
    size: [f32; 2],
    /// `[min_x, min_y, width, height]`.
    view_box: [f32; 4],
    paths: Vec<CasePath>,
    /// An SDF icon (tinted by the style).
    #[serde(default)]
    sdf: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CasePath {
    d: String,
    /// `#rrggbb` or `#rrggbbaa`.
    #[serde(default)]
    fill: Option<String>,
    #[serde(default)]
    stroke: Option<String>,
    #[serde(default)]
    stroke_width: f32,
}

/// Where the location puck is.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseLocation {
    /// `[lng, lat]`.
    position: [f64; 2],
    /// Metres.
    #[serde(default)]
    accuracy: Option<f64>,
    /// Degrees clockwise from north.
    #[serde(default)]
    heading: Option<f64>,
}

/// The puck's look: Level's default, with the app's icons (registered in `icons`) and colours (`#rrggbb[aa]`) where
/// given.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CasePuck {
    #[serde(default)]
    dot_icon: Option<String>,
    #[serde(default)]
    heading_icon: Option<String>,
    #[serde(default)]
    dot_color: Option<String>,
    #[serde(default)]
    heading_color: Option<String>,
}

impl CasePuck {
    fn style(&self) -> Result<PuckStyle, String> {
        let color = |hex_color: &Option<String>, default: [f32; 4]| -> Result<[f32; 4], String> {
            Ok(match hex_color {
                Some(c) => hex(c)?.map(|v| f32::from(v) / 255.0),
                None => default,
            })
        };
        let default = PuckStyle::default();
        Ok(PuckStyle {
            dot_icon: self.dot_icon.as_deref().map(Into::into),
            heading_icon: self.heading_icon.as_deref().map(Into::into),
            dot_color: color(&self.dot_color, default.dot_color)?,
            heading_color: color(&self.heading_color, default.heading_color)?,
            ..default
        })
    }
}

/// `#rrggbb` or `#rrggbbaa` as RGBA bytes.
fn hex(color: &str) -> Result<[u8; 4], String> {
    let digits =
        color.strip_prefix('#').filter(|d| d.len() == 6 || d.len() == 8).ok_or(format!("bad colour {color}"))?;
    let byte = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).map_err(|e| format!("bad colour {color}: {e}"));
    Ok([byte(0)?, byte(2)?, byte(4)?, if digits.len() == 8 { byte(6)? } else { 255 }])
}

impl CaseIcon {
    fn vector(&self) -> Result<VectorIcon, String> {
        let paths = self
            .paths
            .iter()
            .map(|p| {
                Ok(VectorPath {
                    data: p.d.clone(),
                    fill: p.fill.as_deref().map(hex).transpose()?,
                    even_odd: false,
                    stroke: match &p.stroke {
                        Some(color) => Some(VectorStroke { color: hex(color)?, width: p.stroke_width, round: true }),
                        None => None,
                    },
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(VectorIcon { size_dp: self.size, view_box: self.view_box, paths })
    }
}

impl Case {
    fn default_style() -> String {
        "style.jsonc".into()
    }

    fn default_size() -> [u32; 2] {
        [256, 256]
    }

    fn default_pixel_ratio() -> f32 {
        1.0
    }

    fn default_tolerance() -> u8 {
        2
    }

    fn default_allowed() -> f64 {
        0.0005
    }

    fn camera(&self) -> Result<Camera, String> {
        let center = match (self.center, self.tile_corner) {
            (Some([lng, lat]), None) => LngLat::new(lng, lat),
            (None, Some([z, x, y])) => {
                let n = f64::from(1u32 << z);
                let lat = (std::f64::consts::PI * (1.0 - 2.0 * f64::from(y) / n)).sinh().atan().to_degrees();
                LngLat::new(f64::from(x) / n * 360.0 - 180.0, lat)
            }
            _ => return Err("case.json needs either `center` or `tile_corner`".into()),
        };
        Ok(Camera { bearing: self.bearing, pitch: self.pitch, ..Camera::new(center, self.zoom) })
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bless = args.iter().any(|a| a == "--bless");
    let filters: Vec<&str> = args.iter().filter(|a| !a.starts_with('-')).map(String::as_str).collect();
    let root = repo().join("tests").join("render");
    let mut names: Vec<String> = std::fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .filter_map(|entry| entry.ok().filter(|e| e.path().is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| filters.is_empty() || filters.iter().any(|f| name.contains(f)))
        .collect();
    names.sort();

    println!("\nrunning {} render tests", names.len());
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("render");
    let mut failures = Vec::new();
    for name in &names {
        let start = Instant::now();
        match run(&root.join(name), &out.join(name), bless) {
            Ok(note) => println!("render {name} ... ok{note} ({:.1} s)", start.elapsed().as_secs_f64()),
            Err(error) => {
                println!("render {name} ... FAILED");
                failures.push((name, error));
            }
        }
    }
    if !failures.is_empty() {
        println!("\nfailures:");
        for (name, error) in &failures {
            println!("\n---- {name} ----\n{error}");
        }
        println!("\nrender test result: FAILED. {} passed; {} failed", names.len() - failures.len(), failures.len());
        std::process::exit(1);
    }
    println!("\nrender test result: ok. {} passed; 0 failed\n", names.len());
}

/// Runs the case in `dir`, writing what it drew to `out`. Returns a note for the report.
fn run(dir: &Path, out: &Path, bless: bool) -> Result<String, String> {
    let text = std::fs::read_to_string(dir.join("case.json")).map_err(|e| format!("case.json: {e}"))?;
    let case: Case = serde_json::from_str(&text).map_err(|e| format!("case.json: {e}"))?;
    check(&case, dir, out, bless).map_err(|e| format!("{}\n{e}", case.description))
}

fn check(case: &Case, dir: &Path, out: &Path, bless: bool) -> Result<String, String> {
    let style = match &case.builtin {
        Some(name) => builtin_style(name),
        None => {
            let file = &case.style;
            let text = std::fs::read_to_string(dir.join(file)).map_err(|e| format!("{file}: {e}"))?;
            MapStyle::from_jsonc(&text).map_err(|e| format!("{file}:\n{e}"))?
        }
    };

    let engine = engine(Arc::new(Fixtures { failing: case.failing.clone() }));
    for (name, icon) in &case.icons {
        engine.add_vector_icon(name, icon.vector()?, icon.sdf).map_err(|e| format!("icon {name}: {e}"))?;
    }
    let map = engine.create_map(case.camera()?);
    map.resize(case.size[0], case.size[1], case.pixel_ratio);
    map.set_language(case.language.as_deref());
    if let Some(puck) = &case.puck {
        map.set_puck_style(puck.style()?);
    }
    if let Some(location) = &case.location {
        let [lng, lat] = location.position;
        map.set_location(Some(Location {
            accuracy: location.accuracy,
            heading: location.heading,
            animated: false,
            ..Location::new(LngLat::new(lng, lat))
        }));
    }
    map.set_style(style.with_theme(case.theme.as_deref()));
    let partial = !case.failing.is_empty();
    let snapshot = map.snapshot(if partial { SETTLE } else { TIMEOUT })?;
    let actual = snapshot.image;
    save_png(&out.join("actual.png"), &actual);
    if !partial && !snapshot.complete {
        return Err(format!("tiles still missing after {TIMEOUT:?}"));
    }
    if partial && snapshot.complete {
        return Err("complete, although some tiles can't load".into());
    }

    let expected_path = dir.join("expected.png");
    if bless {
        save_png(&expected_path, &actual);
        return Ok(" (blessed)".into());
    }
    let expected = load_png(&expected_path).map_err(|e| {
        format!(
            "{}: {e}\n(to accept what it draws now, run with --bless; it drew {})",
            expected_path.display(),
            out.join("actual.png").display()
        )
    })?;
    if (expected.width, expected.height) != (actual.width, actual.height) {
        return Err(format!(
            "drew {}×{} px, expected {}×{}",
            actual.width, actual.height, expected.width, expected.height
        ));
    }
    let (different, worst, diff) = compare(&actual, &expected, case.tolerance);
    let total = (actual.width * actual.height) as usize;
    if different as f64 > case.allowed * total as f64 {
        save_png(&out.join("diff.png"), &diff);
        return Err(format!(
            "{different} of {total} px differ by more than {} (at most {:.0} may; the largest difference is {worst})\n\
             expected: {}\nactual:   {}\ndiff:     {}",
            case.tolerance,
            case.allowed * total as f64,
            expected_path.display(),
            out.join("actual.png").display(),
            out.join("diff.png").display(),
        ));
    }
    Ok(if different > 0 { format!(" ({different} px within the allowance)") } else { String::new() })
}

/// How many pixels differ by more than `tolerance` in some channel, the largest difference, and a picture of where:
/// differing pixels red, the rest the expected picture faded.
fn compare(actual: &Image, expected: &Image, tolerance: u8) -> (usize, u8, Image) {
    let mut diff = Image { width: actual.width, height: actual.height, rgba: Vec::with_capacity(actual.rgba.len()) };
    let (mut different, mut worst) = (0, 0u8);
    for (a, e) in actual.rgba.chunks_exact(4).zip(expected.rgba.chunks_exact(4)) {
        let delta = a.iter().zip(e).map(|(&a, &e)| a.abs_diff(e)).max().unwrap_or(0);
        worst = worst.max(delta);
        if delta > tolerance {
            different += 1;
            diff.rgba.extend_from_slice(&[255, 0, 0, 255]);
        } else {
            let fade = |c: u8| 191 + c / 4;
            diff.rgba.extend_from_slice(&[fade(e[0]), fade(e[1]), fade(e[2]), 255]);
        }
    }
    (different, worst, diff)
}

/// Reads an 8-bit RGBA PNG (as [`save_png`] writes them).
fn load_png(path: &Path) -> Result<Image, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().map_err(|e| e.to_string())?;
    let mut rgba = vec![0; reader.output_buffer_size().ok_or("image too large")?];
    let info = reader.next_frame(&mut rgba).map_err(|e| e.to_string())?;
    if (info.color_type, info.bit_depth) != (png::ColorType::Rgba, png::BitDepth::Eight) {
        return Err(format!("not 8-bit RGBA: {:?} {:?}", info.color_type, info.bit_depth));
    }
    rgba.truncate(info.buffer_size());
    Ok(Image { width: info.width, height: info.height, rgba })
}
