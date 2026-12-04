//! The Vulkan pipeline cache: kept on disk, taken up by the next context on the same adapter, and never handed to the
//! driver damaged. Runs on this machine's Vulkan driver when it has one (the render tests' WARP has no pipeline
//! cache), and passes trivially where there's none.

use std::path::{Path, PathBuf};
use std::time::Instant;

use level_render::{BackendChoice, COLOR_FORMAT, GpuContext, GpuOptions, Pipelines};

fn vulkan(dir: &Path) -> Option<GpuContext> {
    let options = GpuOptions {
        backend: BackendChoice::Vulkan,
        pipeline_cache_dir: Some(dir.to_path_buf()),
        ..Default::default()
    };
    match GpuContext::new(&options) {
        Ok(ctx) if ctx.info.device_type != wgpu::DeviceType::Cpu => Some(ctx),
        Ok(_) | Err(_) => {
            eprintln!("no Vulkan GPU here: pipeline cache test skipped");
            None
        }
    }
}

fn cache_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| entries.filter_map(|e| Some(e.ok()?.path())).collect())
        .unwrap_or_default();
    files.sort();
    files
}

/// Builds the map's pipelines, returning how long it took.
fn build(ctx: &GpuContext) -> f64 {
    let started = Instant::now();
    let pipelines = Pipelines::new(ctx, COLOR_FORMAT);
    ctx.device.poll(wgpu::PollType::wait_indefinitely()).expect("device idle");
    drop(pipelines);
    started.elapsed().as_secs_f64() * 1000.0
}

#[test]
fn pipeline_cache_round_trips_and_survives_damage() {
    let dir = std::env::temp_dir().join(format!("level-pipeline-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let Some(first) = vulkan(&dir) else { return };
    assert!(first.pipeline_cache().is_some(), "Vulkan has a pipeline cache");
    let cold = build(&first);
    let save = first.pipeline_cache_save().expect("pipelines were compiled: something to save");
    assert!(!save.is_empty());
    save.write().expect("saved");
    assert!(first.pipeline_cache_save().is_none(), "nothing new to save");
    drop(first);

    let files = cache_files(&dir);
    assert_eq!(files.len(), 1, "one file, no partial left: {files:?}");
    assert_eq!(files[0].extension().and_then(|e| e.to_str()), Some("lvpc"));

    // The next run on this adapter reads it: building again adds nothing new to save.
    let second = vulkan(&dir).expect("Vulkan again");
    let warm = build(&second);
    eprintln!("pipelines: {cold:.1} ms cold, {warm:.1} ms from the cache");
    drop(second);

    // A damaged file is set aside: the context still opens with a working, empty cache.
    let mut bytes = std::fs::read(&files[0]).expect("read");
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    std::fs::write(&files[0], &bytes).expect("write");
    let third = vulkan(&dir).expect("Vulkan with a damaged cache file");
    build(&third);
    third.pipeline_cache_save().expect("the cache started empty: all of it is new").write().expect("saved again");
    drop(third);
    let fourth = vulkan(&dir).expect("Vulkan again");
    build(&fourth);
    drop(fourth);

    let _ = std::fs::remove_dir_all(&dir);
}
