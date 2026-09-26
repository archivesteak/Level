//! Loading one tile: disk cache → host fetch → disk cache write → build, on the worker pool, cancellable at every step.
//!
//! The loader moves bytes and runs the caller's build step; it knows nothing about styles or the GPU. What it hands
//! back ([`Loaded`]) goes to the GPU thread, which decides about retries and fallbacks.
//!
//! Nothing here holds the engine's shared state: fetch completions can outlive the engine on host threads, and a
//! worker job must never drop the last reference to the pool it runs on.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::cache::{CacheKey, DiskCache};
use crate::fetch::{FetchCompletion, FetchRequest, FetchResult, Fetcher};
use crate::worker::{JobHandle, WorkerPool};

/// Turns a tile's (inflated) bytes into whatever the caller needs. Runs on a worker. An `Err` means the data is bad
/// (it won't be retried).
pub(crate) type Build<T> = Arc<dyn Fn(&CacheKey, &[u8]) -> Result<T, String> + Send + Sync>;

/// Receives the outcome of a load, exactly once unless the load was cancelled. Called on a worker thread.
pub(crate) type Done<T> = Arc<dyn Fn(Loaded<T>) + Send + Sync>;

/// How a load ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Loaded<T> {
    /// Built from fresh or cached bytes. `stale` when the bytes came from an older version of the tileset because
    /// the current one couldn't be fetched.
    Data { value: T, stale: bool },
    /// There's no data at this tile (HTTP 204/404).
    Empty,
    /// It couldn't be fetched and there's no cached copy (offline, timeouts, 5xx). Worth retrying later.
    Unavailable(String),
    /// The bytes are bad (corrupt gzip or tile). Not worth retrying this session.
    Corrupt(String),
}

/// What to load.
#[derive(Clone, Debug)]
pub(crate) struct LoadRequest {
    pub key: CacheKey,
    pub url: String,
    /// Higher is more urgent.
    pub priority: i32,
}

/// Starts loads. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Loader {
    workers: Arc<WorkerPool>,
    cache: Option<Arc<DiskCache>>,
    fetcher: Arc<dyn Fetcher>,
    next_request: Arc<AtomicU64>,
}

struct LoadState {
    cancelled: AtomicBool,
    /// The queued worker job, so cancelling can drop it before it starts.
    job: Mutex<Option<JobHandle>>,
    /// The fetch in flight, or 0.
    fetch: AtomicU64,
    fetcher: Arc<dyn Fetcher>,
}

/// Cancels a load. Dropping it does *not* cancel.
pub(crate) struct LoadHandle(Arc<LoadState>);

impl LoadHandle {
    /// Stops the load wherever it is: a queued job is skipped, a fetch in flight is cancelled, and no result is
    /// delivered afterwards (a build already running finishes, but its result is dropped).
    pub fn cancel(&self) {
        let state = &self.0;
        state.cancelled.store(true, Ordering::Release);
        if let Some(job) = state.job.lock().take() {
            job.cancel();
        }
        let fetch = state.fetch.swap(0, Ordering::AcqRel);
        if fetch != 0 {
            state.fetcher.cancel(fetch);
        }
    }

    /// A handle to no load, for tests of what starts loads.
    #[cfg(test)]
    pub fn detached() -> Self {
        struct Nowhere;
        impl Fetcher for Nowhere {
            fn fetch(&self, _request: FetchRequest, _completion: FetchCompletion) {}
            fn cancel(&self, _id: crate::fetch::RequestId) {}
        }
        Self(Arc::new(LoadState {
            cancelled: AtomicBool::new(false),
            job: Mutex::new(None),
            fetch: AtomicU64::new(0),
            fetcher: Arc::new(Nowhere),
        }))
    }
}

/// A load in progress, carried from step to step.
struct Task<T> {
    request: LoadRequest,
    build: Build<T>,
    done: Done<T>,
    state: Arc<LoadState>,
    loader: Loader,
}

impl<T> Clone for Task<T> {
    fn clone(&self) -> Self {
        Self {
            request: self.request.clone(),
            build: self.build.clone(),
            done: self.done.clone(),
            state: self.state.clone(),
            loader: self.loader.clone(),
        }
    }
}

impl<T: Send + 'static> Task<T> {
    fn cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::Acquire)
    }

    fn finish(&self, loaded: Loaded<T>) {
        if !self.cancelled() {
            (self.done)(loaded);
        }
    }

    /// Queues `step` on the worker pool at this load's priority.
    fn on_worker(self, step: impl FnOnce(Self) + Send + 'static) {
        let state = self.state.clone();
        let workers = self.loader.workers.clone();
        let priority = i64::from(self.request.priority);
        let mut job = state.job.lock();
        if self.cancelled() {
            return;
        }
        *job = Some(workers.submit(priority, move || step(self)));
    }

    /// Step 1 (worker): the disk cache, else the network.
    fn start(self) {
        if self.cancelled() {
            return;
        }
        let cached = self.loader.cache.as_ref().and_then(|cache| cache.get(&self.request.key));
        match cached {
            Some(bytes) => self.build(&bytes, false),
            None => self.fetch(),
        }
    }

    /// Step 2: ask the host to fetch. The completion runs on a host thread.
    fn fetch(self) {
        let id = self.loader.next_request.fetch_add(1, Ordering::Relaxed);
        self.state.fetch.store(id, Ordering::Release);
        if self.cancelled() {
            return;
        }
        let request = FetchRequest { id, url: self.request.url.clone(), priority: self.request.priority };
        let fetcher = self.loader.fetcher.clone();
        let task = self.clone();
        let completion = FetchCompletion::new(id, Arc::new(move |_, result| task.clone().fetched(result)));
        fetcher.fetch(request, completion);
    }

    /// Step 3 (host thread): hand the response to a worker.
    fn fetched(self, result: FetchResult) {
        self.state.fetch.store(0, Ordering::Release);
        match result {
            FetchResult::Cancelled => {}
            FetchResult::NoContent => self.finish(Loaded::Empty),
            FetchResult::Ok(bytes) => self.on_worker(move |task| {
                if task.cancelled() {
                    return;
                }
                if let Some(cache) = &task.loader.cache
                    && let Err(e) = cache.put(&task.request.key, &bytes)
                {
                    log::warn!("tile cache write failed: {e}");
                }
                task.build(&bytes, false);
            }),
            FetchResult::Failed(message) => self.on_worker(move |task| {
                // Offline or failing: an older version of the tileset is better than nothing.
                let stale = task.loader.cache.as_ref().and_then(|cache| cache.get_any_version(&task.request.key));
                match stale {
                    Some(bytes) => task.build(&bytes, true),
                    None => task.finish(Loaded::Unavailable(message)),
                }
            }),
        }
    }

    /// Step 4 (worker): inflate if needed and build.
    fn build(&self, bytes: &[u8], stale: bool) {
        if self.cancelled() {
            return;
        }
        let inflated;
        let bytes = if is_gzip(bytes) {
            match gunzip(bytes) {
                Ok(data) => {
                    inflated = data;
                    &inflated[..]
                }
                Err(e) => return self.finish(Loaded::Corrupt(format!("bad gzip data: {e}"))),
            }
        } else {
            bytes
        };
        let loaded = match (self.build)(&self.request.key, bytes) {
            Ok(value) => Loaded::Data { value, stale },
            Err(e) => Loaded::Corrupt(e),
        };
        self.finish(loaded);
    }
}

impl Loader {
    pub fn new(workers: Arc<WorkerPool>, cache: Option<Arc<DiskCache>>, fetcher: Arc<dyn Fetcher>) -> Self {
        Self { workers, cache, fetcher, next_request: Arc::new(AtomicU64::new(1)) }
    }

    /// Starts loading `request`; `done` receives the outcome unless the load is cancelled first.
    pub fn load<T: Send + 'static>(&self, request: LoadRequest, build: Build<T>, done: Done<T>) -> LoadHandle {
        let state = self.new_state();
        let task = Task { request, build, done, state: state.clone(), loader: self.clone() };
        task.on_worker(Task::start);
        LoadHandle(state)
    }

    /// Starts a load whose data is made on a worker instead of fetched (tiles cut from GeoJSON, say): `job` runs at
    /// `priority` and `done` receives its outcome, unless the load is cancelled first.
    pub fn run<T: Send + 'static>(
        &self,
        priority: i32,
        job: impl FnOnce() -> Loaded<T> + Send + 'static,
        done: Done<T>,
    ) -> LoadHandle {
        let state = self.new_state();
        let task_state = state.clone();
        let mut slot = state.job.lock();
        *slot = Some(self.workers.submit(i64::from(priority), move || {
            let cancelled = || task_state.cancelled.load(Ordering::Acquire);
            if cancelled() {
                return;
            }
            let loaded = job();
            if !cancelled() {
                done(loaded);
            }
        }));
        drop(slot);
        LoadHandle(state)
    }

    /// This loader without the disk cache: every load fetches, for data whose URL doesn't change when it does.
    pub fn uncached(&self) -> Self {
        Self { cache: None, ..self.clone() }
    }

    fn new_state(&self) -> Arc<LoadState> {
        Arc::new(LoadState {
            cancelled: AtomicBool::new(false),
            job: Mutex::new(None),
            fetch: AtomicU64::new(0),
            fetcher: self.fetcher.clone(),
        })
    }
}

/// Whether `bytes` start with the gzip magic number.
pub(crate) fn is_gzip(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x1F, 0x8B])
}

/// Inflates a gzip stream (flate2 on the zlib-rs backend).
pub(crate) fn gunzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len() * 3);
    flate2::read::MultiGzDecoder::new(bytes).read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::RequestId;
    use std::collections::HashMap;
    use std::io::Write;
    use std::sync::mpsc;
    use std::time::Duration;

    /// A fetcher whose responses the test controls.
    #[derive(Default)]
    struct FakeFetcher {
        pending: parking_lot::Mutex<HashMap<RequestId, (String, FetchCompletion)>>,
        cancelled: parking_lot::Mutex<Vec<RequestId>>,
        requests: AtomicU64,
    }

    impl FakeFetcher {
        fn wait_for_request(&self) -> (RequestId, String) {
            for _ in 0..500 {
                if let Some((&id, (url, _))) = self.pending.lock().iter().next() {
                    return (id, url.clone());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no fetch request arrived");
        }

        fn respond(&self, id: RequestId, result: FetchResult) {
            let (_, completion) = self.pending.lock().remove(&id).expect("pending request");
            completion.complete(result);
        }
    }

    impl Fetcher for FakeFetcher {
        fn fetch(&self, request: FetchRequest, completion: FetchCompletion) {
            self.requests.fetch_add(1, Ordering::SeqCst);
            self.pending.lock().insert(request.id, (request.url, completion));
        }

        fn cancel(&self, id: RequestId) {
            self.cancelled.lock().push(id);
        }
    }

    struct Setup {
        loader: Loader,
        fetcher: Arc<FakeFetcher>,
        cache: Arc<DiskCache>,
        _dir: TempDir,
    }

    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn setup(name: &str) -> Setup {
        let dir = std::env::temp_dir().join(format!("level-loader-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = Arc::new(DiskCache::open(&dir, 1 << 20).unwrap());
        let fetcher = Arc::new(FakeFetcher::default());
        let loader = Loader::new(Arc::new(WorkerPool::new(2)), Some(cache.clone()), fetcher.clone());
        Setup { loader, fetcher, cache, _dir: TempDir(dir) }
    }

    fn key(version: &str) -> CacheKey {
        CacheKey { source: "base".into(), version: version.into(), z: 14, x: 2605, y: 5846 }
    }

    fn request(version: &str) -> LoadRequest {
        LoadRequest { key: key(version), url: format!("https://tiles.test/{version}/14/2605/5846.pbf"), priority: 1 }
    }

    /// A build step that returns the bytes as a string, or fails on "bad".
    fn build() -> Build<String> {
        Arc::new(|_, bytes| {
            let text = String::from_utf8(bytes.to_vec()).map_err(|e| e.to_string())?;
            if text == "bad" { Err("bad tile".into()) } else { Ok(text) }
        })
    }

    fn channel() -> (Done<String>, mpsc::Receiver<Loaded<String>>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        (Arc::new(move |loaded| tx.lock().send(loaded).unwrap()), rx)
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn fetches_on_a_miss_caches_and_then_hits_the_cache() {
        let s = setup("miss");
        let (done, rx) = channel();
        let _handle = s.loader.load(request("v1"), build(), done.clone());
        let (id, url) = s.fetcher.wait_for_request();
        assert_eq!(url, "https://tiles.test/v1/14/2605/5846.pbf");
        s.fetcher.respond(id, FetchResult::Ok(b"tile".to_vec()));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Data { value: "tile".into(), stale: false });
        assert_eq!(s.cache.get(&key("v1")).as_deref(), Some(&b"tile"[..]));

        let _handle = s.loader.load(request("v1"), build(), done);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Data { value: "tile".into(), stale: false });
        assert_eq!(s.fetcher.requests.load(Ordering::SeqCst), 1, "the second load must come from the cache");
    }

    #[test]
    fn gzip_is_cached_compressed_and_built_inflated() {
        let s = setup("gzip");
        let (done, rx) = channel();
        let _handle = s.loader.load(request("v1"), build(), done);
        let (id, _) = s.fetcher.wait_for_request();
        let compressed = gzip(b"hello tile");
        s.fetcher.respond(id, FetchResult::Ok(compressed.clone()));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Data { value: "hello tile".into(), stale: false });
        assert_eq!(s.cache.get(&key("v1")), Some(compressed));
    }

    #[test]
    fn no_content_is_empty() {
        let s = setup("empty");
        let (done, rx) = channel();
        let _handle = s.loader.load(request("v1"), build(), done);
        let (id, _) = s.fetcher.wait_for_request();
        s.fetcher.respond(id, FetchResult::NoContent);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Empty);
    }

    #[test]
    fn failures_fall_back_to_an_older_version() {
        let s = setup("stale");
        s.cache.put(&key("v1"), b"old tile").unwrap();
        let (done, rx) = channel();
        let _handle = s.loader.load(request("v2"), build(), done.clone());
        let (id, _) = s.fetcher.wait_for_request();
        s.fetcher.respond(id, FetchResult::Failed("offline".into()));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Data { value: "old tile".into(), stale: true });

        // Nothing cached at all: unavailable, to be retried.
        let other = LoadRequest { key: CacheKey { x: 1, ..key("v2") }, ..request("v2") };
        let _handle = s.loader.load(other, build(), done);
        let (id, _) = s.fetcher.wait_for_request();
        s.fetcher.respond(id, FetchResult::Failed("offline".into()));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Unavailable("offline".into()));
    }

    #[test]
    fn bad_data_is_corrupt() {
        let s = setup("corrupt");
        let (done, rx) = channel();
        let _handle = s.loader.load(request("v1"), build(), done.clone());
        let (id, _) = s.fetcher.wait_for_request();
        s.fetcher.respond(id, FetchResult::Ok(b"bad".to_vec()));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Corrupt("bad tile".into()));

        let other = LoadRequest { key: CacheKey { x: 1, ..key("v1") }, ..request("v1") };
        let _handle = s.loader.load(other, build(), done);
        let (id, _) = s.fetcher.wait_for_request();
        s.fetcher.respond(id, FetchResult::Ok(vec![0x1F, 0x8B, 1, 2, 3]));
        assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Loaded::Corrupt(m) if m.starts_with("bad gzip")));
    }

    #[test]
    fn cancelling_a_fetch_cancels_it_at_the_host_and_drops_the_result() {
        let s = setup("cancel");
        let (done, rx) = channel();
        let handle = s.loader.load(request("v1"), build(), done);
        let (id, _) = s.fetcher.wait_for_request();
        handle.cancel();
        assert_eq!(*s.fetcher.cancelled.lock(), [id]);
        s.fetcher.respond(id, FetchResult::Ok(b"late".to_vec()));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "a cancelled load delivers nothing");
        assert!(s.cache.get(&key("v1")).is_none(), "a cancelled load writes nothing");
    }

    #[test]
    fn jobs_deliver_what_they_make_unless_cancelled() {
        let s = setup("run");
        let (done, rx) = channel();
        let _handle = s.loader.run(1, || Loaded::Data { value: "made".to_string(), stale: false }, done.clone());
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Data { value: "made".into(), stale: false });
        let _handle = s.loader.run(1, || Loaded::Empty, done.clone());
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Empty);

        // Cancelled while queued: the job never runs.
        let (gate_tx, gate_rx) = crossbeam_channel::bounded::<()>(0);
        for _ in 0..2 {
            let gate = gate_rx.clone();
            s.loader.workers.submit(i64::MAX, move || {
                let _ = gate.recv();
            });
        }
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let handle = s.loader.run(
            1,
            move || {
                flag.store(true, Ordering::SeqCst);
                Loaded::Empty
            },
            done,
        );
        handle.cancel();
        drop(gate_tx);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(!ran.load(Ordering::SeqCst));
        assert_eq!(s.fetcher.requests.load(Ordering::SeqCst), 0, "nothing is fetched");
    }

    #[test]
    fn uncached_loads_always_fetch_and_write_nothing() {
        let s = setup("uncached");
        s.cache.put(&key("v1"), b"cached").unwrap();
        let (done, rx) = channel();
        let _handle = s.loader.uncached().load(request("v1"), build(), done);
        let (id, _) = s.fetcher.wait_for_request();
        s.fetcher.respond(id, FetchResult::Ok(b"fresh".to_vec()));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Loaded::Data { value: "fresh".into(), stale: false });
        assert_eq!(s.cache.get(&key("v1")).as_deref(), Some(&b"cached"[..]), "the cache is untouched");
    }

    #[test]
    fn cancelling_before_the_job_runs_skips_everything() {
        let s = setup("cancel-early");
        // Occupy both workers so the load stays queued.
        let (gate_tx, gate_rx) = crossbeam_channel::bounded::<()>(0);
        for _ in 0..2 {
            let gate = gate_rx.clone();
            s.loader.workers.submit(i64::MAX, move || {
                let _ = gate.recv();
            });
        }
        let (done, rx) = channel();
        let handle = s.loader.load(request("v1"), build(), done);
        handle.cancel();
        drop(gate_tx);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(s.fetcher.requests.load(Ordering::SeqCst), 0);
    }
}
