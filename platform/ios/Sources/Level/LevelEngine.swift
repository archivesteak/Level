import Foundation
import LevelCore
import os
import UIKit

/// The process-wide map engine: the GPU, worker threads and tile cache every map shares.
///
/// It starts on first use (`LevelEngine.shared`); touch it early (for example in `App.init`) so the GPU is warm by the
/// time a map appears. It pauses GPU work while the app is in the background, as iOS requires.
@MainActor
public final class LevelEngine {
    public static let shared = LevelEngine()

    /// The graphics API in use once the GPU is ready ("Metal"), for diagnostics.
    public private(set) var backend: String?

    let handle: OpaquePointer
    private let host: EngineHost
    private let logger = Logger(subsystem: "com.monogon.level", category: "engine")
    private var observers: [NSObjectProtocol] = []

    /// A live map view, held weakly: a map that's gone stops getting events.
    private struct Listener {
        weak var view: LevelMapView?
    }

    /// Each map's view, by map id, for its events.
    private var listeners: [UInt64: Listener] = [:]

    /// Icons registered for markers, by what they were made from, with how many markers use each.
    var sharedIcons: [MarkerIconKey: SharedIcon] = [:]
    private var nextIcon: UInt64 = 0

    /// A fresh name for an icon the SDK registers.
    func newIconName() -> String {
        nextIcon += 1
        return "level.marker.\(nextIcon)"
    }

    /// Sends the events of map `map` to `view` while it lives.
    func listen(map: UInt64, view: LevelMapView) {
        listeners = listeners.filter { $0.value.view != nil }
        listeners[map] = Listener(view: view)
    }

    private init() {
        let host = EngineHost()
        let cacheDir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("level", isDirectory: true)
        var config = LvlEngineConfig(
            cache_dir: nil,
            cache_max_bytes: 250 * 1024 * 1024,
            backend: LVL_BACKEND_METAL,
            host: host.callbacks()
        )
        let engine = cacheDir.path.withCString { path in
            config.cache_dir = path
            return lvl_engine_new(&config)
        }
        guard let engine else { fatalError("lvl_engine_new failed") }
        handle = engine
        self.host = host
        host.connect(engine: engine) { [weak self] in self?.drainEvents() }

        let center = NotificationCenter.default
        observers.append(center.addObserver(
            forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main
        ) { _ in host.pause() })
        observers.append(center.addObserver(
            forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main
        ) { _ in host.resume() })
    }

    private func drainEvents() {
        while let event = lvl_engine_poll_event(handle) {
            let text = String(cString: event)
            lvl_string_free(event)
            guard let object = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any] else {
                logger.error("Level sent an event that isn't JSON: \(text, privacy: .public)")
                continue
            }
            if let map = (object["map"] as? NSNumber)?.uint64Value, let view = listeners[map]?.view {
                view.receive(event: object)
            }
            switch object["type"] as? String {
            case "gpu_ready":
                let name = object["backend"] as? String
                backend = name
                let adapter = object["adapter"] as? String ?? "?"
                logger.info("GPU ready: \(name ?? "?", privacy: .public) on \(adapter, privacy: .public)")
            case "failed":
                logger.error("Level failed: \(object["message"] as? String ?? "", privacy: .public)")
            case "first_frame":
                logger.info("First complete frame of map \(String(describing: object["map"] ?? "?"), privacy: .public)")
            case "camera_changed", "camera_idle", "frame_wanted":
                break
            default:
                logger.debug("\(text, privacy: .public)")
            }
        }
    }
}
