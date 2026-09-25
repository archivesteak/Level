//! Network access. The engine decides what to fetch and when; the host does the fetching
//! (OkHttp on Android, URLSession on iOS, the built-in [`HttpFetcher`] on desktop).

use std::fmt;
use std::sync::Arc;

/// Identifies one fetch, so it can be cancelled and matched with its response.
pub type RequestId = u64;

/// What the engine wants fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchRequest {
    /// Unique per engine.
    pub id: RequestId,
    /// An absolute `http(s)` URL.
    pub url: String,
    /// Higher is more urgent (visible tiles before prefetch). Hosts may ignore it.
    pub priority: i32,
}

/// How a fetch ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchResult {
    /// HTTP 2xx with the body. Bodies may still be gzip-compressed (the engine asks for `Accept-Encoding: gzip`
    /// and keeps tiles compressed on disk); the engine detects and inflates them itself.
    Ok(Vec<u8>),
    /// HTTP 204 or 404: there's no data here (e.g. a tile outside the source). Not retried.
    NoContent,
    /// Anything else: offline, timeouts, 5xx. Retried with backoff.
    Failed(String),
    /// The fetch was cancelled.
    Cancelled,
}

type Callback = dyn Fn(RequestId, FetchResult) + Send + Sync;

/// Hands a response back to the engine. Cheap to clone; call [`complete`](Self::complete) exactly once per request.
#[derive(Clone)]
pub struct FetchCompletion {
    id: RequestId,
    callback: Arc<Callback>,
}

impl fmt::Debug for FetchCompletion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchCompletion").field("id", &self.id).finish()
    }
}

impl FetchCompletion {
    pub(crate) fn new(id: RequestId, callback: Arc<Callback>) -> Self {
        Self { id, callback }
    }

    /// The request this completes.
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// Delivers the result. Callable from any thread.
    pub fn complete(self, result: FetchResult) {
        (self.callback)(self.id, result);
    }
}

/// Fetches bytes for the engine. Implementations must be non-blocking: start the request and return.
pub trait Fetcher: Send + Sync + 'static {
    /// Starts fetching `request.url`. Send `Accept-Encoding: gzip` and don't inflate the body.
    fn fetch(&self, request: FetchRequest, completion: FetchCompletion);
    /// Cancels a request that's no longer needed. Completing it afterwards (with anything) is allowed.
    fn cancel(&self, id: RequestId);
}

/// Maps an HTTP status code and body to a [`FetchResult`], the same way on every platform.
pub fn result_from_status(status: u16, body: Vec<u8>) -> FetchResult {
    match status {
        204 | 404 => FetchResult::NoContent,
        200..=299 => FetchResult::Ok(body),
        other => FetchResult::Failed(format!("HTTP {other}")),
    }
}

#[cfg(feature = "http")]
pub use http::HttpFetcher;

#[cfg(feature = "http")]
mod http {
    use super::*;
    use std::collections::HashSet;
    use std::io::Read;
    use std::time::Duration;

    use crossbeam_channel::{Receiver, Sender, unbounded};
    use parking_lot::Mutex;

    /// A blocking-IO fetcher on a small thread pool, for desktop apps and tools (ureq with rustls).
    pub struct HttpFetcher {
        queue: Sender<(FetchRequest, FetchCompletion)>,
        /// Requests waiting for a thread. Cancelling removes the id, and a thread skips requests no longer in it, so
        /// the set only ever holds what's queued.
        queued: Arc<Mutex<HashSet<RequestId>>>,
    }

    impl fmt::Debug for HttpFetcher {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("HttpFetcher").finish_non_exhaustive()
        }
    }

    impl HttpFetcher {
        /// Starts `threads` fetch threads sharing one connection pool.
        pub fn new(threads: usize) -> Self {
            let (queue, jobs) = unbounded::<(FetchRequest, FetchCompletion)>();
            let queued = Arc::new(Mutex::new(HashSet::new()));
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .user_agent(concat!("Level/", env!("CARGO_PKG_VERSION")))
                .build()
                .into();
            for i in 0..threads.max(1) {
                let jobs: Receiver<(FetchRequest, FetchCompletion)> = jobs.clone();
                let agent = agent.clone();
                let queued = queued.clone();
                std::thread::Builder::new()
                    .name(format!("level-http-{i}"))
                    .spawn(move || {
                        for (request, completion) in jobs {
                            if !queued.lock().remove(&request.id) {
                                completion.complete(FetchResult::Cancelled);
                                continue;
                            }
                            completion.complete(fetch_one(&agent, &request.url));
                        }
                    })
                    .expect("spawn http thread");
            }
            Self { queue, queued }
        }
    }

    fn fetch_one(agent: &ureq::Agent, url: &str) -> FetchResult {
        let response =
            agent.get(url).header("Accept-Encoding", "gzip").config().http_status_as_error(false).build().call();
        match response {
            Ok(response) => {
                let status = response.status().as_u16();
                let mut body = Vec::new();
                // ureq only inflates when its own gzip feature is on; with it off the body stays compressed, as wanted.
                match response.into_body().into_reader().read_to_end(&mut body) {
                    Ok(_) => result_from_status(status, body),
                    Err(e) => FetchResult::Failed(e.to_string()),
                }
            }
            Err(e) => FetchResult::Failed(e.to_string()),
        }
    }

    impl Fetcher for HttpFetcher {
        fn fetch(&self, request: FetchRequest, completion: FetchCompletion) {
            let id = request.id;
            self.queued.lock().insert(id);
            if let Err(err) = self.queue.send((request, completion)) {
                self.queued.lock().remove(&id);
                let (_, completion) = err.into_inner();
                completion.complete(FetchResult::Failed("fetcher stopped".into()));
            }
        }

        fn cancel(&self, id: RequestId) {
            self.queued.lock().remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping() {
        assert_eq!(result_from_status(200, vec![1]), FetchResult::Ok(vec![1]));
        assert_eq!(result_from_status(206, vec![]), FetchResult::Ok(vec![]));
        assert_eq!(result_from_status(204, vec![]), FetchResult::NoContent);
        assert_eq!(result_from_status(404, vec![9]), FetchResult::NoContent);
        assert!(matches!(result_from_status(503, vec![]), FetchResult::Failed(_)));
        assert!(matches!(result_from_status(301, vec![]), FetchResult::Failed(_)));
    }

    #[test]
    fn completion_delivers_once() {
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let completion = FetchCompletion::new(7, Arc::new(move |id, r| sink.lock().push((id, r))));
        assert_eq!(completion.id(), 7);
        completion.complete(FetchResult::NoContent);
        assert_eq!(*seen.lock(), vec![(7, FetchResult::NoContent)]);
    }
}
