//! The driver's compiled pipelines, kept on disk between runs (Vulkan; docs/PLAN.md §4.9).
//!
//! Building the map's pipelines compiles every shader variant for the GPU. A Vulkan driver can hand that work back
//! as a blob, and take it again next launch, when the same pipelines then build in a fraction of the time. Level keeps
//! one file per adapter, `{dir}/{wgpu::util::pipeline_cache_key}.lvpc`.
//!
//! The file is the blob behind a small header: `LVPC`, a format version and a checksum of the blob. Only a whole,
//! unchanged blob reaches the driver: a torn write, a truncated file or flipped bits are caught here and the cache
//! starts empty instead, because a driver handed garbage may crash rather than refuse it. wgpu and the driver then
//! check that the blob suits this device and driver version, and start empty when it doesn't (after a driver update).
//!
//! Writes go to a `.partial` file first, renamed over the old one, so a crash mid-write leaves the old cache.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: &[u8; 4] = b"LVPC";
const VERSION: u32 = 1;
const HEADER_BYTES: usize = 4 + 4 + 8;

/// The pipeline cache and the file it came from.
pub(crate) struct PipelineCache {
    pub cache: wgpu::PipelineCache,
    path: PathBuf,
    /// Checksum of what the file holds (0 when there's no file): saving the same blob again is skipped.
    saved: AtomicU64,
}

impl PipelineCache {
    /// Opens the cache for `info`'s adapter in `dir`, with what an earlier run saved there when it's whole. `None`
    /// on backends without pipeline caches (everything but Vulkan) or when the device wasn't opened with
    /// [`wgpu::Features::PIPELINE_CACHE`].
    pub fn open(device: &wgpu::Device, info: &wgpu::AdapterInfo, dir: &Path) -> Option<Self> {
        if !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            return None;
        }
        let key = wgpu::util::pipeline_cache_key(info)?;
        let path = dir.join(format!("{key}.lvpc"));
        let stored = match fs::read(&path) {
            Ok(file) => {
                let blob = unwrap(&file);
                if blob.is_none() {
                    log::warn!("pipeline cache {} is damaged: starting afresh", path.display());
                }
                blob.map(|blob| (blob.to_vec(), checksum(blob)))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                log::warn!("pipeline cache {} unreadable: {e}", path.display());
                None
            }
        };
        let (data, saved) = match &stored {
            Some((blob, sum)) => (Some(blob.as_slice()), *sum),
            None => (None, 0),
        };
        // SAFETY: `data` is what `PipelineCache::get_data` gave an earlier run on an adapter with this cache key (the
        // file is named after it), whole and unchanged (its checksum matches). wgpu checks its header against this
        // adapter and the driver checks its own, and with `fallback` a blob either rejects becomes an empty cache.
        let cache = unsafe {
            device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor { label: Some("level"), data, fallback: true })
        };
        log::info!(
            "pipeline cache: {}",
            match &stored {
                Some((blob, _)) => format!("{} KB from the last run", blob.len() / 1024),
                None => "empty".into(),
            }
        );
        Some(Self { cache, path, saved: AtomicU64::new(saved) })
    }

    /// What to write to keep the cache: `None` when it's what the file already holds (or the driver has nothing).
    pub fn pending_save(&self) -> Option<PipelineCacheSave> {
        let blob = self.cache.get_data()?;
        let sum = checksum(&blob);
        if blob.is_empty() || self.saved.swap(sum, Ordering::AcqRel) == sum {
            return None;
        }
        Some(PipelineCacheSave { path: self.path.clone(), blob, sum })
    }
}

/// A pipeline cache blob to write to its file, off the GPU thread if need be ([`GpuContext::pipeline_cache_save`]).
///
/// [`GpuContext::pipeline_cache_save`]: crate::GpuContext::pipeline_cache_save
#[derive(Debug)]
pub struct PipelineCacheSave {
    path: PathBuf,
    blob: Vec<u8>,
    sum: u64,
}

impl PipelineCacheSave {
    /// Writes the blob next to its file and renames it into place.
    pub fn write(self) -> io::Result<()> {
        let mut file = Vec::with_capacity(HEADER_BYTES + self.blob.len());
        file.extend_from_slice(MAGIC);
        file.extend_from_slice(&VERSION.to_le_bytes());
        file.extend_from_slice(&self.sum.to_le_bytes());
        file.extend_from_slice(&self.blob);
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let partial = self.path.with_extension("partial");
        fs::write(&partial, &file)?;
        fs::rename(&partial, &self.path)?;
        log::debug!("pipeline cache saved: {} KB", self.blob.len() / 1024);
        Ok(())
    }

    /// The blob's size in bytes.
    pub fn len(&self) -> usize {
        self.blob.len()
    }

    /// Whether the blob is empty (never, as handed out).
    pub fn is_empty(&self) -> bool {
        self.blob.is_empty()
    }
}

/// The blob in a cache file, when the file is whole and of this format.
fn unwrap(file: &[u8]) -> Option<&[u8]> {
    let (header, blob) = file.split_at_checked(HEADER_BYTES)?;
    let (magic, rest) = header.split_at(4);
    let (version, sum) = rest.split_at(4);
    let version = u32::from_le_bytes(version.try_into().ok()?);
    let sum = u64::from_le_bytes(sum.try_into().ok()?);
    (magic == MAGIC && version == VERSION && !blob.is_empty() && checksum(blob) == sum).then_some(blob)
}

/// 64-bit FNV-1a: enough to tell a damaged file from a whole one (it's not a defence against tampering, which
/// needs write access to the app's cache folder anyway).
fn checksum(bytes: &[u8]) -> u64 {
    // Eight lanes, folded at the end: the same strength against damage, several times faster than byte at a time.
    let mut lanes = [0xcbf2_9ce4_8422_2325_u64; 8];
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        for (lane, &byte) in lanes.iter_mut().zip(chunk) {
            *lane = (*lane ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    let mut sum = 0xcbf2_9ce4_8422_2325_u64 ^ bytes.len() as u64;
    for byte in chunks.remainder().iter().copied().chain(lanes.iter().flat_map(|lane| lane.to_le_bytes())) {
        sum = (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_of(blob: &[u8]) -> Vec<u8> {
        let mut file = MAGIC.to_vec();
        file.extend_from_slice(&VERSION.to_le_bytes());
        file.extend_from_slice(&checksum(blob).to_le_bytes());
        file.extend_from_slice(blob);
        file
    }

    #[test]
    fn whole_files_open_and_damaged_ones_dont() {
        let blob: Vec<u8> = (0..1000u32).map(|i| (i * 7 % 251) as u8).collect();
        let file = file_of(&blob);
        assert_eq!(unwrap(&file), Some(blob.as_slice()));
        // Torn: cut anywhere.
        for len in [0, 3, HEADER_BYTES, HEADER_BYTES + 1, file.len() - 1] {
            assert_eq!(unwrap(&file[..len]), None, "cut at {len}");
        }
        // Any one bit flipped, header or blob.
        for at in [0, 5, 9, HEADER_BYTES, HEADER_BYTES + 500, file.len() - 1] {
            let mut bad = file.clone();
            bad[at] ^= 0x10;
            assert_eq!(unwrap(&bad), None, "flipped at {at}");
        }
        // Another format version.
        let mut other = file.clone();
        other[4] = 2;
        assert_eq!(unwrap(&other), None);
    }

    #[test]
    fn checksum_sees_order_and_length() {
        assert_ne!(checksum(b"abcdefgh12345678"), checksum(b"12345678abcdefgh"));
        assert_ne!(checksum(&[0; 16]), checksum(&[0; 17]));
        assert_ne!(checksum(&[]), checksum(&[0]));
    }
}
