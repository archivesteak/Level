//! A small priority thread pool for tile work (decode, geometry, shaping, glyph SDFs, disk IO).
//!
//! Jobs with a higher priority run first; equal priorities run in submission order. A job can be cancelled any time
//! before it starts, which is how tiles that scrolled away stop costing CPU.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::thread::JoinHandle;

use parking_lot::{Condvar, Mutex};

type Task = Box<dyn FnOnce() + Send + 'static>;

struct Job {
    priority: i64,
    seq: u64,
    cancelled: Arc<AtomicBool>,
    task: Task,
}

impl PartialEq for Job {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for Job {}

impl PartialOrd for Job {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Job {
    fn cmp(&self, other: &Self) -> Ordering {
        // Max-heap: higher priority first, then lower sequence number (FIFO).
        self.priority.cmp(&other.priority).then_with(|| other.seq.cmp(&self.seq))
    }
}

struct Shared {
    queue: Mutex<BinaryHeap<Job>>,
    ready: Condvar,
    shutdown: AtomicBool,
    seq: AtomicU64,
}

/// Cancels a submitted job if it hasn't started yet. Dropping the handle does *not* cancel.
#[derive(Clone, Debug)]
pub struct JobHandle(Arc<AtomicBool>);

impl JobHandle {
    /// Stops the job from running if it's still queued. Has no effect once it has started.
    pub fn cancel(&self) {
        self.0.store(true, AtomicOrdering::Relaxed);
    }

    /// Whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(AtomicOrdering::Relaxed)
    }
}

/// A fixed set of worker threads draining one shared priority queue.
pub struct WorkerPool {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for WorkerPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPool").field("threads", &self.threads.len()).finish()
    }
}

impl WorkerPool {
    /// The default thread count: one less than the available cores, between 1 and 3.
    /// The GPU thread and the app's UI thread need the remaining cores.
    pub fn default_threads() -> usize {
        std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1)).clamp(1, 3)
    }

    /// Starts `threads` workers named `level-worker-N`.
    pub fn new(threads: usize) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(BinaryHeap::new()),
            ready: Condvar::new(),
            shutdown: AtomicBool::new(false),
            seq: AtomicU64::new(0),
        });
        let threads = (0..threads.max(1))
            .map(|i| {
                let shared = shared.clone();
                std::thread::Builder::new()
                    .name(format!("level-worker-{i}"))
                    .spawn(move || worker_loop(&shared))
                    .expect("spawn worker thread")
            })
            .collect();
        Self { shared, threads }
    }

    /// Queues `task` at `priority` (higher runs first).
    pub fn submit(&self, priority: i64, task: impl FnOnce() + Send + 'static) -> JobHandle {
        let cancelled = Arc::new(AtomicBool::new(false));
        let seq = self.shared.seq.fetch_add(1, AtomicOrdering::Relaxed);
        self.shared.queue.lock().push(Job { priority, seq, cancelled: cancelled.clone(), task: Box::new(task) });
        self.shared.ready.notify_one();
        JobHandle(cancelled)
    }

    /// Jobs waiting to start (cancelled ones included until a worker skips them).
    pub fn queued(&self) -> usize {
        self.shared.queue.lock().len()
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        // Set the flag under the queue lock: a worker checks it under the same lock before waiting, so it either sees
        // the flag or is already waiting when the notification arrives. Setting it outside could lose the wakeup.
        {
            let _queue = self.shared.queue.lock();
            self.shared.shutdown.store(true, AtomicOrdering::Release);
        }
        self.shared.ready.notify_all();
        let current = std::thread::current().id();
        for thread in self.threads.drain(..) {
            // If the last reference to the pool is dropped by one of its own jobs, that worker can't join itself: it
            // is detached instead and exits when the job returns (it sees the shutdown flag).
            if thread.thread().id() != current {
                let _ = thread.join();
            }
        }
    }
}

fn worker_loop(shared: &Shared) {
    loop {
        let job = {
            let mut queue = shared.queue.lock();
            loop {
                if shared.shutdown.load(AtomicOrdering::Acquire) {
                    return;
                }
                if let Some(job) = queue.pop() {
                    break job;
                }
                shared.ready.wait(&mut queue);
            }
        };
        if job.cancelled.load(AtomicOrdering::Relaxed) {
            continue;
        }
        // A panicking job must not take the worker down with it; the engine reports the failure through its result.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job.task)).is_err() {
            log::error!("a worker job panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn runs_jobs_in_priority_order() {
        let pool = WorkerPool::new(1);
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (tx, rx) = mpsc::channel();
        // Block the only worker so the rest queue up, then release it.
        pool.submit(100, move || {
            let _ = gate_rx.recv();
        });
        for (priority, name) in [(1, "low"), (10, "high"), (5, "mid"), (10, "high2")] {
            let tx = tx.clone();
            pool.submit(priority, move || tx.send(name).unwrap());
        }
        gate_tx.send(()).unwrap();
        let order: Vec<_> = (0..4).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert_eq!(order, ["high", "high2", "mid", "low"]);
    }

    #[test]
    fn cancelled_jobs_never_run() {
        let pool = WorkerPool::new(1);
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (tx, rx) = mpsc::channel();
        pool.submit(100, move || {
            let _ = gate_rx.recv();
        });
        let tx2 = tx.clone();
        let doomed = pool.submit(1, move || tx2.send("doomed").unwrap());
        pool.submit(0, move || tx.send("kept").unwrap());
        doomed.cancel();
        gate_tx.send(()).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "kept");
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn survives_a_panicking_job() {
        let pool = WorkerPool::new(1);
        let (tx, rx) = mpsc::channel();
        pool.submit(1, || panic!("boom"));
        pool.submit(0, move || tx.send(42).unwrap());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 42);
    }

    #[test]
    fn a_job_may_drop_the_last_reference_to_its_pool() {
        let pool = Arc::new(WorkerPool::new(2));
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (tx, rx) = mpsc::channel();
        let inner = pool.clone();
        pool.submit(0, move || {
            let _ = gate_rx.recv(); // wait until the test has dropped its reference
            drop(inner); // the last one: the pool is dropped on its own worker
            tx.send(()).unwrap();
        });
        drop(pool);
        gate_tx.send(()).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).expect("job ran and dropped the pool without deadlocking");
    }

    #[test]
    fn drop_joins_threads() {
        let pool = WorkerPool::new(3);
        for _ in 0..100 {
            pool.submit(0, || std::thread::sleep(Duration::from_micros(10)));
        }
        drop(pool); // must not hang
    }
}
