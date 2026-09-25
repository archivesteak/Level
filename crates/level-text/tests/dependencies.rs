//! Build check: harfrust and skrifa must share one `read-fonts`.
//!
//! Both re-export read-fonts types (`FontRef`, `GlyphId`…). If they resolve to two versions, the types stop being
//! interchangeable and the crate fails to build in confusing ways, or worse, two copies of the font parser end up in
//! the binary. Upgrade harfrust and skrifa together (see `skrifa = "=…"` in the workspace manifest).

use std::process::Command;

#[test]
fn one_read_fonts_version() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let output = Command::new(cargo)
        .args(["tree", "--offline", "--manifest-path", manifest, "--edges", "normal,build,dev"])
        .args(["--prefix", "none", "--format", "{p}"])
        .output()
        .expect("cargo runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "cargo tree failed:\n{stderr}");

    // One line per package, such as "read-fonts v0.43.3" (repeats end in " (*)").
    let package_versions = |name: &str| {
        let prefix = format!("{name} v");
        let mut versions: Vec<String> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix(prefix.as_str()))
            .map(|rest| rest.split(' ').next().unwrap_or(rest).to_owned())
            .collect();
        versions.sort_unstable();
        versions.dedup();
        versions
    };
    let read_fonts = package_versions("read-fonts");
    assert_eq!(read_fonts.len(), 1, "level-text depends on several read-fonts versions: {read_fonts:?}");
    assert_eq!(package_versions("harfrust").len(), 1);
    assert_eq!(package_versions("skrifa").len(), 1);
}
