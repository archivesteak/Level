//! Link options for the Android library (docs/PLAN.md §5, "Release profile").

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // Android's packed relocations (APS2), which its loader reads from API 23 on (Level needs 24): the relocation
        // table goes from 320 KB to 39 KB on arm64. (RELR packs tighter but needs API 28.)
        println!("cargo::rustc-link-arg-cdylib=-Wl,--pack-dyn-relocs=android");
    }
}
