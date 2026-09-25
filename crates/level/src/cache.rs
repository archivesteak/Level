//! The on-disk tile cache: plain files in the OS cache folder, capped by size, least recently used evicted first.
//!
//! Layout: `{root}/{source}/{version}/{z}/{x}/{y}.bin`. Tile URLs are versioned (the TileJSON names the build), so a
//! stored tile never needs revalidating; when a source moves to a new version, older versions still serve as a
//! fallback until the new tiles arrive. Writes go to a temp file and are renamed into place, so a crash can't leave a
//! half-written tile. The OS may delete anything here at any time; that's just a cache miss.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use parking_lot::Mutex;

const LIVE_CLOCK_START: u64 = 1 << 40;

/// Which tile a cache entry holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// The source id from the style.
    pub source: String,
    /// The tileset version (from TileJSON), or `""` for unversioned sources.
    pub version: String,
    /// Zoom.
    pub z: u8,
    /// Column.
    pub x: u32,
    /// Row.
    pub y: u32,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    size: u64,
    last_used: u64,
}

#[derive(Default)]
struct Index {
    entries: HashMap<CacheKey, Entry>,
    total: u64,
}

/// A size-capped file cache for tiles. Safe to share between threads.
pub struct DiskCache {
    root: PathBuf,
    max_bytes: u64,
    index: Mutex<Index>,
    clock: AtomicU64,
    temp_counter: AtomicU64,
}

impl std::fmt::Debug for DiskCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let index = self.index.lock();
        f.debug_struct("DiskCache")
            .field("root", &self.root)
            .field("entries", &index.entries.len())
            .field("bytes", &index.total)
            .field("max_bytes", &self.max_bytes)
            .finish()
    }
}

/// Keeps path components to a safe character set so source ids and versions can't escape the cache folder.
fn sanitize(component: &str) -> String {
    let cleaned: String = component
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    match cleaned.as_str() {
        "" => "_".into(),
        "." | ".." => cleaned.replace('.', "_"),
        _ => cleaned,
    }
}

impl DiskCache {
    /// Opens (creating if needed) a cache in `root` holding at most `max_bytes`. Call [`scan`](Self::scan) once,
    /// off the main thread, to pick up tiles stored by earlier runs.
    pub fn open(root: impl Into<PathBuf>, max_bytes: u64) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            max_bytes,
            index: Mutex::new(Index::default()),
            // Live uses count up from 2^40; tiles found by `scan` are numbered below that in modification order, so
            // anything used this run is always "newer" than what was left on disk.
            clock: AtomicU64::new(LIVE_CLOCK_START),
            temp_counter: AtomicU64::new(0),
        })
    }

    fn path(&self, key: &CacheKey) -> PathBuf {
        let version = if key.version.is_empty() { "_".to_string() } else { sanitize(&key.version) };
        self.root
            .join(sanitize(&key.source))
            .join(version)
            .join(key.z.to_string())
            .join(key.x.to_string())
            .join(format!("{}.bin", key.y))
    }

    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    /// Reads a tile, marking it recently used. `None` on a miss (or if the OS purged the file).
    pub fn get(&self, key: &CacheKey) -> Option<Vec<u8>> {
        let data = fs::read(self.path(key)).ok();
        let mut index = self.index.lock();
        match &data {
            Some(bytes) => {
                let last_used = self.tick();
                let size = bytes.len() as u64;
                match index.entries.insert(key.clone(), Entry { size, last_used }) {
                    Some(old) => index.total = index.total - old.size + size,
                    None => index.total += size,
                }
            }
            None => {
                if let Some(old) = index.entries.remove(key) {
                    index.total -= old.size;
                }
            }
        }
        data
    }

    /// Reads the tile at the same z/x/y from the newest *other* version of the source, for showing something while
    /// the current version's tile downloads.
    pub fn get_any_version(&self, key: &CacheKey) -> Option<Vec<u8>> {
        let candidate = {
            let index = self.index.lock();
            index
                .entries
                .iter()
                .filter(|(k, _)| k.source == key.source && k.z == key.z && k.x == key.x && k.y == key.y)
                .filter(|(k, _)| k.version != key.version)
                .max_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
        };
        candidate.and_then(|k| self.get(&k))
    }

    /// Stores a tile atomically, then evicts least-recently-used tiles if over the size cap.
    pub fn put(&self, key: &CacheKey, data: &[u8]) -> io::Result<()> {
        let path = self.path(key);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let temp = path.with_extension(format!("tmp{}", self.temp_counter.fetch_add(1, Ordering::Relaxed)));
        fs::write(&temp, data)?;
        if let Err(e) = fs::rename(&temp, &path) {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        let size = data.len() as u64;
        let last_used = self.tick();
        let victims = {
            let mut index = self.index.lock();
            match index.entries.insert(key.clone(), Entry { size, last_used }) {
                Some(old) => index.total = index.total - old.size + size,
                None => index.total += size,
            }
            self.collect_victims(&mut index, key)
        };
        for victim in victims {
            let _ = fs::remove_file(self.path(&victim));
        }
        Ok(())
    }

    /// Picks least-recently-used entries until the cache fits, never evicting `keep`.
    fn collect_victims(&self, index: &mut Index, keep: &CacheKey) -> Vec<CacheKey> {
        if index.total <= self.max_bytes {
            return Vec::new();
        }
        let mut by_age: Vec<(u64, CacheKey)> =
            index.entries.iter().filter(|(k, _)| *k != keep).map(|(k, e)| (e.last_used, k.clone())).collect();
        by_age.sort_unstable_by_key(|(age, _)| *age);
        let mut victims = Vec::new();
        for (_, key) in by_age {
            if index.total <= self.max_bytes {
                break;
            }
            if let Some(entry) = index.entries.remove(&key) {
                index.total -= entry.size;
                victims.push(key);
            }
        }
        victims
    }

    /// Indexes the tiles already on disk (from earlier runs), oldest-modified first so they're evicted first, and
    /// trims the cache to its cap. Leftover temp files from a crash are removed.
    pub fn scan(&self) -> io::Result<()> {
        let mut found: Vec<(SystemTime, CacheKey, u64)> = Vec::new();
        walk(&self.root, &mut |path, meta| {
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return };
            if ext.starts_with("tmp") {
                let _ = fs::remove_file(path);
                return;
            }
            if ext != "bin" {
                return;
            }
            if let Some(key) = key_from_path(&self.root, path) {
                found.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), key, meta.len()));
            }
        })?;
        found.sort_by_key(|(modified, _, _)| *modified);
        let victims = {
            let mut index = self.index.lock();
            for (age, (_, key, size)) in (0u64..).zip(found) {
                if index.entries.contains_key(&key) {
                    continue; // touched by a get/put that raced the scan: that entry is fresher
                }
                index.entries.insert(key, Entry { size, last_used: age });
                index.total += size;
            }
            let keep = CacheKey { source: String::new(), version: String::new(), z: 0, x: 0, y: 0 };
            self.collect_victims(&mut index, &keep)
        };
        for victim in victims {
            let _ = fs::remove_file(self.path(&victim));
        }
        Ok(())
    }

    /// Total bytes indexed.
    pub fn size(&self) -> u64 {
        self.index.lock().total
    }

    /// Number of tiles indexed.
    pub fn len(&self) -> usize {
        self.index.lock().entries.len()
    }

    /// Whether nothing is indexed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Deletes everything.
    pub fn clear(&self) -> io::Result<()> {
        let mut index = self.index.lock();
        index.entries.clear();
        index.total = 0;
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

fn walk(dir: &Path, visit: &mut dyn FnMut(&Path, &fs::Metadata)) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let path = entry.path();
        if meta.is_dir() {
            walk(&path, visit)?;
        } else {
            visit(&path, &meta);
        }
    }
    Ok(())
}

fn key_from_path(root: &Path, path: &Path) -> Option<CacheKey> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<&str> = relative.iter().filter_map(|c| c.to_str()).collect();
    let [source, version, z, x, file] = parts.as_slice() else { return None };
    let y = file.strip_suffix(".bin")?;
    Some(CacheKey {
        source: (*source).to_string(),
        version: if *version == "_" { String::new() } else { (*version).to_string() },
        z: z.parse().ok()?,
        x: x.parse().ok()?,
        y: y.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("level-cache-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn key(version: &str, z: u8, x: u32, y: u32) -> CacheKey {
        CacheKey { source: "base".into(), version: version.into(), z, x, y }
    }

    #[test]
    fn put_get_roundtrip() {
        let dir = temp_dir("roundtrip");
        let cache = DiskCache::open(&dir, 1 << 20).unwrap();
        assert_eq!(cache.get(&key("v1", 14, 1, 2)), None);
        cache.put(&key("v1", 14, 1, 2), b"hello").unwrap();
        assert_eq!(cache.get(&key("v1", 14, 1, 2)).as_deref(), Some(&b"hello"[..]));
        assert_eq!(cache.size(), 5);
        cache.put(&key("v1", 14, 1, 2), b"hi").unwrap();
        assert_eq!(cache.size(), 2, "overwrites replace the old size");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn evicts_least_recently_used() {
        let dir = temp_dir("evict");
        let cache = DiskCache::open(&dir, 25).unwrap();
        cache.put(&key("v", 1, 0, 0), &[0; 10]).unwrap();
        cache.put(&key("v", 1, 0, 1), &[0; 10]).unwrap();
        assert!(cache.get(&key("v", 1, 0, 0)).is_some()); // 0/0 is now the most recently used
        cache.put(&key("v", 1, 1, 0), &[0; 10]).unwrap(); // 30 bytes > 25: evict 0/1
        assert!(cache.get(&key("v", 1, 0, 1)).is_none());
        assert!(cache.get(&key("v", 1, 0, 0)).is_some());
        assert!(cache.get(&key("v", 1, 1, 0)).is_some());
        assert!(cache.size() <= 25);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn never_evicts_what_was_just_written() {
        let dir = temp_dir("oversize");
        let cache = DiskCache::open(&dir, 5).unwrap();
        cache.put(&key("v", 1, 0, 0), &[0; 10]).unwrap();
        assert!(cache.get(&key("v", 1, 0, 0)).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scan_restores_index_and_removes_temp_files() {
        let dir = temp_dir("scan");
        {
            let cache = DiskCache::open(&dir, 1 << 20).unwrap();
            cache.put(&key("v1", 3, 4, 5), b"abc").unwrap();
            cache.put(&key("", 3, 4, 6), b"de").unwrap();
        }
        let leftover = dir.join("base").join("v1").join("3").join("4").join("9.tmp7");
        fs::write(&leftover, b"junk").unwrap();
        let cache = DiskCache::open(&dir, 1 << 20).unwrap();
        cache.scan().unwrap();
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.size(), 5);
        assert!(!leftover.exists());
        assert_eq!(cache.get(&key("", 3, 4, 6)).as_deref(), Some(&b"de"[..]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn falls_back_to_another_version() {
        let dir = temp_dir("versions");
        let cache = DiskCache::open(&dir, 1 << 20).unwrap();
        cache.put(&key("old", 14, 7, 7), b"old tile").unwrap();
        assert_eq!(cache.get(&key("new", 14, 7, 7)), None);
        assert_eq!(cache.get_any_version(&key("new", 14, 7, 7)).as_deref(), Some(&b"old tile"[..]));
        assert_eq!(cache.get_any_version(&key("old", 14, 7, 7)), None, "only other versions count");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hostile_names_stay_inside_the_cache() {
        let dir = temp_dir("sanitize");
        let cache = DiskCache::open(&dir, 1 << 20).unwrap();
        let evil = CacheKey { source: "../../etc".into(), version: "..".into(), z: 1, x: 2, y: 3 };
        cache.put(&evil, b"x").unwrap();
        let path = cache.path(&evil);
        assert!(path.starts_with(&dir), "{path:?} escaped {dir:?}");
        assert_eq!(cache.get(&evil).as_deref(), Some(&b"x"[..]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn purged_files_are_misses() {
        let dir = temp_dir("purged");
        let cache = DiskCache::open(&dir, 1 << 20).unwrap();
        cache.put(&key("v", 2, 2, 2), b"abc").unwrap();
        fs::remove_file(cache.path(&key("v", 2, 2, 2))).unwrap(); // the OS cleared the cache folder
        assert_eq!(cache.get(&key("v", 2, 2, 2)), None);
        assert_eq!(cache.size(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
