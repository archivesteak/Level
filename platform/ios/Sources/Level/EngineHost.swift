import Foundation
import LevelCore
import QuartzCore

/// What the engine calls back into, from its own threads: tile fetching (URLSession), the display link, and the
/// "events are waiting" wake-up. Passed to Rust as `LvlHost.ctx`. Thread-safe: all state is behind `lock`.
final class EngineHost: @unchecked Sendable {
    private let session: URLSession
    private let lock = NSLock()
    private var _engine: OpaquePointer?
    private var tasks: [UInt64: URLSessionTask] = [:]
    private var onWake: (@MainActor @Sendable () -> Void)?
    let displayLink = DisplayLinkThread()

    init() {
        let configuration = URLSessionConfiguration.default
        configuration.httpMaximumConnectionsPerHost = 6
        configuration.timeoutIntervalForRequest = 20
        // The engine keeps its own disk cache of tiles.
        configuration.urlCache = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        session = URLSession(configuration: configuration)
    }

    /// Connects the host to its engine once `lvl_engine_new` has returned.
    func connect(engine: OpaquePointer, onWake: @escaping @MainActor @Sendable () -> Void) {
        lock.withLock {
            _engine = engine
            self.onWake = onWake
        }
        displayLink.connect(engine: engine)
    }

    private var engine: OpaquePointer? {
        lock.withLock { _engine }
    }

    func pause() {
        if let engine { lvl_engine_pause(engine) }
    }

    func resume() {
        if let engine { lvl_engine_resume(engine) }
    }

    func fetch(id: UInt64, url: String, priority: Int32) {
        guard let url = URL(string: url) else {
            complete(id: id, status: -1, body: Data("bad URL".utf8))
            return
        }
        var request = URLRequest(url: url)
        // URLSession inflates gzip transparently; the engine accepts either form.
        request.setValue("gzip", forHTTPHeaderField: "Accept-Encoding")
        let task = session.dataTask(with: request) { [weak self] data, response, error in
            guard let self else { return }
            _ = self.lock.withLock { self.tasks.removeValue(forKey: id) }
            if let error {
                if (error as? URLError)?.code == .cancelled {
                    self.complete(id: id, status: -2, body: nil)
                } else {
                    self.complete(id: id, status: -1, body: Data(error.localizedDescription.utf8))
                }
                return
            }
            let status = (response as? HTTPURLResponse)?.statusCode ?? 200
            self.complete(id: id, status: Int32(clamping: status), body: data)
        }
        task.priority = priority > 0 ? URLSessionTask.highPriority : URLSessionTask.defaultPriority
        lock.withLock { tasks[id] = task }
        task.resume()
    }

    func cancel(id: UInt64) {
        let task = lock.withLock { tasks.removeValue(forKey: id) }
        task?.cancel()
    }

    private func complete(id: UInt64, status: Int32, body: Data?) {
        guard let engine else { return }
        if let body, !body.isEmpty {
            body.withUnsafeBytes { bytes in
                lvl_fetch_complete(engine, id, status, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count)
            }
        } else {
            lvl_fetch_complete(engine, id, status, nil, 0)
        }
    }

    func wake() {
        guard let onWake = lock.withLock({ onWake }) else { return }
        DispatchQueue.main.async {
            MainActor.assumeIsolated { onWake() }
        }
    }

    /// The C callbacks. `ctx` is this object, retained by Rust until `release`.
    func callbacks() -> LvlHost {
        LvlHost(
            ctx: Unmanaged.passRetained(self).toOpaque(),
            fetch: { ctx, id, url, priority in
                guard let ctx, let url else { return }
                EngineHost.from(ctx).fetch(id: id, url: String(cString: url), priority: priority)
            },
            cancel: { ctx, id in
                guard let ctx else { return }
                EngineHost.from(ctx).cancel(id: id)
            },
            wake: { ctx in
                guard let ctx else { return }
                EngineHost.from(ctx).wake()
            },
            request_vsync: { ctx in
                guard let ctx else { return }
                EngineHost.from(ctx).displayLink.request()
            },
            release: { ctx in
                guard let ctx else { return }
                Unmanaged<EngineHost>.fromOpaque(ctx).release()
            }
        )
    }

    private static func from(_ ctx: UnsafeMutableRawPointer) -> EngineHost {
        Unmanaged<EngineHost>.fromOpaque(ctx).takeUnretainedValue()
    }
}

/// A `CADisplayLink` on its own thread's run loop, driving the engine's frames.
///
/// The engine asks for a callback (`request`) only while it has something to draw. The link keeps running while
/// requests keep coming and pauses itself on the first tick nobody asked for, so an idle map costs no wakeups.
final class DisplayLinkThread: NSObject, @unchecked Sendable {
    private let lock = NSLock()
    private var engine: OpaquePointer?
    private var requested = false
    private var paused = true
    // Touched only on the display-link thread (after `init` hands it over).
    private var link: CADisplayLink?
    private var thread: Thread?

    override init() {
        super.init()
        let ready = DispatchSemaphore(value: 0)
        let thread = Thread { [unowned self] in
            let link = CADisplayLink(target: self, selector: #selector(self.tick(_:)))
            link.preferredFrameRateRange = CAFrameRateRange(minimum: 80, maximum: 120, preferred: 120)
            link.isPaused = true
            link.add(to: .current, forMode: .common)
            self.link = link
            ready.signal()
            while !Thread.current.isCancelled {
                RunLoop.current.run(mode: .default, before: .distantFuture)
            }
        }
        thread.name = "level-vsync"
        thread.qualityOfService = .userInteractive
        self.thread = thread
        thread.start()
        ready.wait()
    }

    func connect(engine: OpaquePointer) {
        lock.withLock { self.engine = engine }
    }

    /// One vsync callback, please. Any thread.
    func request() {
        let wasPaused = lock.withLock {
            requested = true
            let wasPaused = paused
            paused = false
            return wasPaused
        }
        if wasPaused, let thread {
            perform(#selector(resumeLink), on: thread, with: nil, waitUntilDone: false)
        }
    }

    @objc private func resumeLink() {
        link?.isPaused = false
    }

    @objc private func tick(_ link: CADisplayLink) {
        let (engine, requested) = lock.withLock {
            let requested = self.requested
            self.requested = false
            if !requested { paused = true }
            return (self.engine, requested)
        }
        guard requested else {
            link.isPaused = true
            return
        }
        if let engine {
            lvl_engine_vsync(engine, UInt64(max(0, link.targetTimestamp) * 1_000_000_000))
        }
    }
}
