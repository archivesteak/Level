import CoreGraphics
import CoreLocation
import LevelCore
import os
import QuartzCore
import UIKit

/// Where a map looks: its centre, zoom (the world is 512 · 2^zoom points wide), bearing (degrees clockwise from north
/// at the top of the map) and pitch (degrees of tilt from looking straight down).
public struct LevelCamera: Equatable, Sendable {
    public var center: CLLocationCoordinate2D
    public var zoom: Double
    public var bearing: Double
    public var pitch: Double

    public init(center: CLLocationCoordinate2D, zoom: Double, bearing: Double = 0, pitch: Double = 0) {
        self.center = center
        self.zoom = zoom
        self.bearing = bearing
        self.pitch = pitch
    }

    /// The whole world.
    public static let world = LevelCamera(center: CLLocationCoordinate2D(latitude: 0, longitude: 0), zoom: 0)

    public static func == (a: LevelCamera, b: LevelCamera) -> Bool {
        a.center.latitude == b.center.latitude && a.center.longitude == b.center.longitude && a.zoom == b.zoom
            && a.bearing == b.bearing && a.pitch == b.pitch
    }

    /// The native camera, with `padding` (the map's content inset: every move keeps it).
    func native(padding: UIEdgeInsets = .zero) -> LvlCamera {
        LvlCamera(
            lng: center.longitude, lat: center.latitude, zoom: zoom, bearing: bearing, pitch: pitch,
            padding_top: padding.top, padding_right: padding.right, padding_bottom: padding.bottom,
            padding_left: padding.left
        )
    }

    init(_ c: LvlCamera) {
        self.init(center: CLLocationCoordinate2D(latitude: c.lat, longitude: c.lng), zoom: c.zoom, bearing: c.bearing,
                  pitch: c.pitch)
    }
}

/// The area between two meridians and two parallels, in degrees. `west` > `east` crosses the antimeridian.
public struct LevelBounds: Equatable, Sendable {
    public var west: Double
    public var south: Double
    public var east: Double
    public var north: Double

    public init(west: Double, south: Double, east: Double, north: Double) {
        self.west = west
        self.south = south
        self.east = east
        self.north = north
    }
}

/// How a camera move gets there.
public enum LevelCameraTransition: Sendable {
    /// At once.
    case jump
    /// Eased, with the platform's curve.
    case ease
    /// Zooming out and back in on the way for long distances.
    case fly

    var native: LvlTransition {
        switch self {
        case .jump: LVL_TRANSITION_JUMP
        case .ease: LVL_TRANSITION_EASE
        case .fly: LVL_TRANSITION_FLY
        }
    }
}

/// Why the camera moved.
public enum LevelCameraChangeReason: Sendable {
    /// The user: a gesture, its momentum, or an animation a gesture started (a double-tap zoom).
    case gesture
    /// An animation the app started (`ease`, `fly`, an animated fit).
    case animation
    /// An immediate change the app made (a jump, new constraints or content inset).
    case api
}

/// Limits for the camera: its zoom and pitch ranges, and the bounds its centre stays in (the edges of the view may go
/// past them).
public struct LevelCameraConstraints: Equatable, Sendable {
    public var minZoom: Double
    public var maxZoom: Double
    public var minPitch: Double
    public var maxPitch: Double
    public var bounds: LevelBounds?

    public init(minZoom: Double = 0, maxZoom: Double = 22, minPitch: Double = 0, maxPitch: Double = 60,
                bounds: LevelBounds? = nil) {
        self.minZoom = minZoom
        self.maxZoom = maxZoom
        self.minPitch = minPitch
        self.maxPitch = maxPitch
        self.bounds = bounds
    }
}

/// Which gestures move the map. Taps and long presses are always reported.
public struct LevelGestures: OptionSet, Sendable {
    public let rawValue: UInt32
    public init(rawValue: UInt32) { self.rawValue = rawValue }

    // The `LVL_GESTURE_*` bits.
    public static let pan = LevelGestures(rawValue: 1)
    public static let zoom = LevelGestures(rawValue: 1 << 1)
    public static let rotate = LevelGestures(rawValue: 1 << 2)
    public static let pitch = LevelGestures(rawValue: 1 << 3)
    public static let doubleTapZoom = LevelGestures(rawValue: 1 << 4)
    public static let twoFingerTapZoom = LevelGestures(rawValue: 1 << 5)
    /// Tap, then hold and drag up or down.
    public static let oneFingerZoom = LevelGestures(rawValue: 1 << 6)

    /// Every gesture but pitch.
    public static let standard: LevelGestures = [.pan, .zoom, .rotate, .doubleTapZoom, .twoFingerTapZoom, .oneFingerZoom]
    public static let all: LevelGestures = [.standard, .pitch]
}

/// A tap or long press on the map: where in the view, where on the map (nil above the horizon), and the `features`
/// there of the style's `interactive` layers, topmost first.
public struct LevelMapTap: Sendable {
    public let point: CGPoint
    public let coordinate: CLLocationCoordinate2D?
    public let features: [LevelFeature]
}

/// A feature's id or property value, as in the map data.
public enum LevelFeatureValue: Hashable, Sendable {
    case string(String)
    case int(Int64)
    case double(Double)
    case bool(Bool)
    /// GeoJSON only.
    case array([LevelFeatureValue])
    /// GeoJSON only.
    case object([String: LevelFeatureValue])
    case null

    /// The string, or nil if it's another kind of value.
    public var stringValue: String? {
        if case .string(let s) = self { s } else { nil }
    }

    /// The number (an `int` too), or nil if it's another kind of value.
    public var doubleValue: Double? {
        switch self {
        case .int(let n): Double(n)
        case .double(let n): n
        default: nil
        }
    }

    /// From `JSONSerialization`'s output.
    init(json value: Any) {
        switch value {
        case let s as String:
            self = .string(s)
        case let n as NSNumber:
            if CFGetTypeID(n) == CFBooleanGetTypeID() {
                self = .bool(n.boolValue)
            } else if CFNumberIsFloatType(n as CFNumber) {
                self = .double(n.doubleValue)
            } else {
                self = .int(n.int64Value)
            }
        case let a as [Any]:
            self = .array(a.map(LevelFeatureValue.init(json:)))
        case let o as [String: Any]:
            self = .object(o.mapValues(LevelFeatureValue.init(json:)))
        default:
            self = .null
        }
    }
}

/// A feature a map draws: from `LevelMapView.queryRenderedFeatures`, or under a tap in `LevelMapTap.features`.
public struct LevelFeature: Hashable, Sendable {
    /// A feature's geometry type.
    public enum Geometry: Hashable, Sendable {
        case point, line, polygon
    }

    /// The id of the style layer that draws it.
    public let layer: String
    /// Its source's id.
    public let source: String
    /// Its tile layer, for vector sources.
    public let sourceLayer: String?
    /// A vector tile feature's number, or a GeoJSON feature's `id` (or `promote_id` property) as in the data; nil when
    /// it has none.
    public let id: LevelFeatureValue?
    public let geometry: Geometry
    public let properties: [String: LevelFeatureValue]

    /// Features as `json.rs` in `level-ffi` writes them.
    static func list(json value: Any?) -> [LevelFeature] {
        (value as? [[String: Any]] ?? []).compactMap { o in
            guard let layer = o["layer"] as? String, let source = o["source"] as? String else { return nil }
            let geometry: Geometry = switch o["geometry"] as? String {
            case "point": .point
            case "line": .line
            default: .polygon
            }
            let id = o["id"].flatMap { $0 is NSNull ? nil : LevelFeatureValue(json: $0) }
            let properties = (o["properties"] as? [String: Any] ?? [:]).mapValues(LevelFeatureValue.init(json:))
            return LevelFeature(layer: layer, source: source, sourceLayer: o["source_layer"] as? String, id: id,
                                geometry: geometry, properties: properties)
        }
    }
}

/// What a map draws: a style that ships with Level, or a Level Style document.
public enum LevelStyle: Equatable, Sendable {
    /// Level Light: a quiet, neutral base map. Its `dark` theme is Level Dark.
    case light
    /// A Level Style document (JSONC; see Level's `docs/STYLE.md`).
    case json(String)
}

let styleLogger = Logger(subsystem: "com.monogon.level", category: "style")

/// A picture of a map, from `LevelMapView.snapshot(timeout:)`.
public struct LevelSnapshot: @unchecked Sendable {
    /// The pixels, at the map's size in pixels.
    public let image: CGImage
    /// Everything in view had loaded (false: the timeout came first).
    public let complete: Bool
}

/// Owns a native map; frees it when the view goes away.
final class MapHandle: @unchecked Sendable {
    let pointer: OpaquePointer

    init(engine: OpaquePointer, camera: LevelCamera) {
        var native = camera.native()
        guard let map = lvl_map_new(engine, &native) else { fatalError("lvl_map_new failed") }
        pointer = map
    }

    deinit {
        lvl_map_free(pointer)
    }
}

/// A Level map as a UIKit view. It renders into its own `CAMetalLayer`. Pans, pinches, rotation, double taps and
/// flings come from UIKit's recognisers and move the map through the engine, like every other platform.
///
/// Camera calls apply at once: `camera`, `point(for:)` and `coordinate(for:)` see them straight away, and the map
/// shows them in its next frame. Markers (`addMarker`, `addMarkerView`) put the app's own things on the map, and
/// `location` the user's location puck. `addLayer`, `setLayerProperty`, `setGeoJSON` and the rest edit the style at
/// runtime.
@MainActor
public final class LevelMapView: UIView, UIGestureRecognizerDelegate {
    override public class var layerClass: AnyClass { CAMetalLayer.self }

    let handle: MapHandle
    let engine: LevelEngine
    private var attached = false
    private var pixelSize: (width: UInt32, height: UInt32) = (0, 0)
    private var discreteRecognizers: [UIGestureRecognizer] = []

    /// Holds the view markers, above the map.
    let markerLayer = MarkerLayerView()
    /// Icon markers' tap handlers, by marker id.
    var iconTaps: [UInt64: () -> Void] = [:]
    /// View markers, by marker id.
    var markerViews: [UInt64: MarkerHost] = [:]
    /// Moves the view markers with the map, frame by frame.
    lazy var follower = MarkerFollower(map: self)
    /// Icons this view's markers use, released when they go.
    var markerIcons: [UInt64: MarkerIconKey] = [:]
    /// The SwiftUI markers this view shows, by their identity (see `LevelMap`).
    var items: [AnyHashable: ShownItem] = [:]
    weak var controller: LevelMapController?

    /// How the location puck looks (see `setLocation(_:animated:)`): its colours and sizes, and the app's icons in
    /// place of Level's dot and heading cone.
    public var puckStyle = LevelPuckStyle() {
        didSet { applyPuckStyle() }
    }

    /// The location as last set (see `location`).
    var puckLocation: LevelLocation?
    /// The puck's style as the engine has it.
    var puckState: PuckStyleState?
    /// Icons the puck's style uses, released when it changes.
    var puckIcons: [MarkerIconKey] = []
    /// A `LevelMap`'s content shows a puck.
    var showsPuck = false
    /// The sources and layers a `LevelMap`'s content put in the style.
    var styleContent = StyleContent()

    /// Overrides the style's background colour when set.
    public var mapBackgroundColor: UIColor? {
        didSet { applyBackground() }
    }

    /// What the map draws. A new style starts in the current `theme`. A style with errors isn't shown: `onStyleError`
    /// gets every problem found, and the map keeps its previous style.
    public var style: LevelStyle = .light {
        didSet { applyStyle() }
    }

    /// One of the style's themes (nil: its base palette), for example `"dark"`. Setting it cross-fades every colour;
    /// see `setTheme(_:animated:)`.
    public var theme: String? {
        get { shownTheme }
        set { setTheme(newValue, animated: true) }
    }

    /// Receives every problem of a style that couldn't be shown. By default they're logged.
    public var onStyleError: ((String) -> Void)?

    /// The language labels show place names in (a BCP 47 tag such as `"de"` or `"zh-Hant"`) where the map data has
    /// them, else English, else the local script. nil has no preference (English first). Defaults to the user's
    /// preferred language.
    public var language: String? {
        didSet {
            if language != oldValue { applyLanguage() }
        }
    }

    private var shownTheme: String?

    /// The camera now.
    public var camera: LevelCamera {
        LevelCamera(nativeCamera)
    }

    private var nativeCamera: LvlCamera {
        var native = LvlCamera()
        _ = lvl_map_camera(handle.pointer, &native)
        return native
    }

    /// The space the app's UI covers (a sheet, a toolbar): the camera's centre is the centre of the rest, and fits
    /// keep clear of it. Changing it keeps the camera, so the map shifts, and stops animations.
    public var contentInset: UIEdgeInsets = .zero {
        didSet {
            guard contentInset != oldValue else { return }
            var insets = LvlInsets(top: contentInset.top, right: contentInset.right, bottom: contentInset.bottom,
                                   left: contentInset.left)
            lvl_map_set_padding(handle.pointer, &insets)
            cameraMoved()
        }
    }

    /// The camera's limits. The camera moves inside new limits at once. (Not `constraints`: that's UIView's layout.)
    public var cameraConstraints: LevelCameraConstraints {
        get {
            var c = LvlConstraints()
            _ = lvl_map_constraints(handle.pointer, &c)
            return LevelCameraConstraints(
                minZoom: c.min_zoom, maxZoom: c.max_zoom, minPitch: c.min_pitch, maxPitch: c.max_pitch,
                bounds: c.has_bounds ? LevelBounds(west: c.west, south: c.south, east: c.east, north: c.north) : nil
            )
        }
        set {
            let b = newValue.bounds
            var c = LvlConstraints(
                min_zoom: newValue.minZoom, max_zoom: newValue.maxZoom, min_pitch: newValue.minPitch,
                max_pitch: newValue.maxPitch, has_bounds: b != nil, west: b?.west ?? 0, south: b?.south ?? 0,
                east: b?.east ?? 0, north: b?.north ?? 0
            )
            lvl_map_set_constraints(handle.pointer, &c)
            cameraMoved()
        }
    }

    /// Which gestures move the map.
    public var gestures: LevelGestures {
        get { LevelGestures(rawValue: lvl_map_gestures(handle.pointer)) }
        set { lvl_map_set_gestures(handle.pointer, newValue.rawValue) }
    }

    /// The camera is moving: a gesture, momentum or an animation. False once everything has settled.
    public private(set) var isMoving = false

    /// Called when the camera moves, at most once a frame, with why.
    public var onCameraChange: ((LevelCameraChangeReason) -> Void)?

    /// Called when the camera has settled after moving.
    public var onCameraIdle: (() -> Void)?

    /// Called with each tap on the map (after the double-tap timeout; taps on markers go to the markers).
    public var onTap: ((LevelMapTap) -> Void)?

    /// Called with each long press on the map.
    public var onLongPress: ((LevelMapTap) -> Void)?

    public init(frame: CGRect = .zero, camera: LevelCamera = .world, style: LevelStyle = .light,
                theme: String? = nil, language: String? = Locale.preferredLanguages.first,
                engine: LevelEngine = .shared) {
        handle = MapHandle(engine: engine.handle, camera: camera)
        self.engine = engine
        self.style = style
        shownTheme = theme
        self.language = language
        super.init(frame: frame)
        isOpaque = true
        isMultipleTouchEnabled = true
        let layer = self.layer as! CAMetalLayer
        layer.isOpaque = true
        layer.framebufferOnly = true
        markerLayer.frame = bounds
        markerLayer.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        addSubview(markerLayer)
        engine.listen(map: lvl_map_id(handle.pointer), view: self)
        // Before the style, so its first tiles are built in the right language.
        applyLanguage()
        applyStyle()
        applyBackground()
        installGestures()
    }

    /// Shows the style in `theme` (nil: its base palette), cross-fading every colour over the style's transition when
    /// `animated`. Geometry isn't rebuilt.
    public func setTheme(_ theme: String?, animated: Bool) {
        guard theme != shownTheme else { return }
        shownTheme = theme
        applyTheme(animated: animated)
    }

    private func applyStyle() {
        switch style {
        case .light:
            lvl_map_set_style_builtin(handle.pointer, LVL_STYLE_LIGHT)
        case .json(let document):
            var error: UnsafeMutablePointer<CChar>?
            let shown = document.withCString { lvl_map_set_style_json(handle.pointer, $0, &error) }
            guard shown else {
                let message = error.map { String(cString: $0) } ?? "the style couldn't be read"
                lvl_string_free(error)
                if let onStyleError {
                    onStyleError(message)
                } else {
                    styleLogger.error("style not shown:\n\(message, privacy: .public)")
                }
                return
            }
        }
        applyTheme(animated: false)
        // The new style has none of the content's sources and layers.
        restoreStyleContent()
    }

    private func applyLanguage() {
        if let language {
            language.withCString { lvl_map_set_language(handle.pointer, $0) }
        } else {
            lvl_map_set_language(handle.pointer, nil)
        }
    }

    private func applyTheme(animated: Bool) {
        if let shownTheme {
            shownTheme.withCString { lvl_map_set_theme(handle.pointer, $0, animated) }
        } else {
            lvl_map_set_theme(handle.pointer, nil, animated)
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("LevelMapView is created in code")
    }

    // MARK: Camera

    /// Moves the camera at once, stopping any animation or fling.
    public func jump(to camera: LevelCamera) {
        var native = camera.native(padding: contentInset)
        lvl_map_jump_to(handle.pointer, &native)
        cameraMoved()
    }

    /// Eases to `camera` over `duration` seconds (0: the platform's default). A touch stops it.
    public func ease(to camera: LevelCamera, duration: TimeInterval = 0) {
        var native = camera.native(padding: contentInset)
        lvl_map_ease_to(handle.pointer, &native, milliseconds(duration))
        cameraMoved()
    }

    /// Flies to `camera`, zooming out and back in on the way for long distances, over `duration` seconds (0: by the
    /// distance). A touch stops it.
    public func fly(to camera: LevelCamera, duration: TimeInterval = 0) {
        var native = camera.native(padding: contentInset)
        lvl_map_fly_to(handle.pointer, &native, milliseconds(duration))
        cameraMoved()
    }

    /// Moves so that `bounds` fits the view inside the content inset plus `padding`, keeping the bearing, without
    /// pitch.
    public func fit(_ bounds: LevelBounds, padding: UIEdgeInsets = .zero, transition: LevelCameraTransition = .ease,
                    duration: TimeInterval = 0) {
        var insets = LvlInsets(top: padding.top, right: padding.right, bottom: padding.bottom, left: padding.left)
        lvl_map_fit_bounds(handle.pointer, bounds.west, bounds.south, bounds.east, bounds.north, &insets,
                           transition.native, milliseconds(duration))
        cameraMoved()
    }

    /// Like `fit(_:padding:transition:duration:)` around `coordinates`. Does nothing if there are none.
    public func fit(_ coordinates: [CLLocationCoordinate2D], padding: UIEdgeInsets = .zero,
                    transition: LevelCameraTransition = .ease, duration: TimeInterval = 0) {
        guard !coordinates.isEmpty else { return }
        let lngLat = coordinates.flatMap { [$0.longitude, $0.latitude] }
        var insets = LvlInsets(top: padding.top, right: padding.right, bottom: padding.bottom, left: padding.left)
        _ = lngLat.withUnsafeBufferPointer {
            lvl_map_fit_points(handle.pointer, $0.baseAddress, coordinates.count, &insets, transition.native,
                               milliseconds(duration))
        }
        cameraMoved()
    }

    /// Stops any animation or fling where it is.
    public func cancelAnimations() {
        lvl_map_cancel_transitions(handle.pointer)
        cameraMoved()
    }

    /// Where `coordinate` is in the view now, or nil if it's behind the camera.
    public func point(for coordinate: CLLocationCoordinate2D) -> CGPoint? {
        var x = 0.0, y = 0.0
        guard lvl_map_project(handle.pointer, coordinate.longitude, coordinate.latitude, &x, &y) else { return nil }
        return CGPoint(x: x, y: y)
    }

    /// The point on the map at `point` in the view, or nil above the horizon.
    public func coordinate(for point: CGPoint) -> CLLocationCoordinate2D? {
        var lng = 0.0, lat = 0.0
        guard lvl_map_unproject(handle.pointer, point.x, point.y, &lng, &lat) else { return nil }
        return CLLocationCoordinate2D(latitude: lat, longitude: lng)
    }

    /// The smallest bounds holding everything in view now.
    public var visibleBounds: LevelBounds {
        var out = [0.0, 0.0, 0.0, 0.0]
        _ = out.withUnsafeMutableBufferPointer { lvl_map_visible_bounds(handle.pointer, $0.baseAddress) }
        return LevelBounds(west: out[0], south: out[1], east: out[2], north: out[3])
    }

    private func milliseconds(_ duration: TimeInterval) -> UInt32 {
        UInt32(max(0, min(duration * 1000, Double(UInt32.max))).rounded())
    }

    /// The app moved the camera: view markers follow, and a controller sees the new camera.
    private func cameraMoved() {
        follower.wake()
        controller?.refresh(from: self)
    }

    // MARK: Events

    /// A map event for this map (see `lvl_engine_poll_event`).
    func receive(event: [String: Any]) {
        switch event["type"] as? String {
        case "camera_changed":
            let reason: LevelCameraChangeReason
            switch event["reason"] as? String {
            case "gesture": reason = .gesture
            case "animation": reason = .animation
            default: reason = .api
            }
            isMoving = true
            follower.wake()
            controller?.cameraChanged(self, reason: reason)
            onCameraChange?(reason)
        case "camera_idle":
            isMoving = false
            controller?.cameraIdle(self)
            onCameraIdle?()
        case "click":
            onTap?(Self.tap(event))
        case "long_press":
            onLongPress?(Self.tap(event))
        case "marker_click":
            if let id = (event["marker"] as? NSNumber)?.uint64Value { iconTaps[id]?() }
        case "frame_wanted":
            // Host-paced (view markers are shown): the map's next frame comes with the follower's.
            follower.wake()
        default:
            break
        }
    }

    private static func tap(_ event: [String: Any]) -> LevelMapTap {
        let number = { (key: String) in (event[key] as? NSNumber)?.doubleValue }
        let point = CGPoint(x: number("x") ?? 0, y: number("y") ?? 0)
        let coordinate = number("lng").flatMap { lng in
            number("lat").map { CLLocationCoordinate2D(latitude: $0, longitude: lng) }
        }
        return LevelMapTap(point: point, coordinate: coordinate, features: LevelFeature.list(json: event["features"]))
    }

    // MARK: Queries

    /// The features the map draws within `radius` points of `point` now, topmost layer first: fills, lines and
    /// circles as drawn, labels and icons where they're shown. Only `layers` (style layer ids) are searched when
    /// given. Markers aren't features.
    ///
    /// It waits for the map's render thread, at most about a frame. Taps don't need it: `LevelMapTap.features` has the
    /// interactive layers' features.
    public func queryRenderedFeatures(at point: CGPoint, radius: CGFloat = 0, layers: [String]? = nil) -> [LevelFeature] {
        query(layers) { lvl_map_query_point(handle.pointer, point.x, point.y, radius, $0, $1) }
    }

    /// Like `queryRenderedFeatures(at:radius:layers:)`, in `rect` of the view.
    public func queryRenderedFeatures(in rect: CGRect, layers: [String]? = nil) -> [LevelFeature] {
        query(layers) { lvl_map_query_box(handle.pointer, rect.minX, rect.minY, rect.maxX, rect.maxY, $0, $1) }
    }

    /// Runs `ask` with `layers` as C strings (null: every layer) and reads the features it returns.
    private func query(
        _ layers: [String]?,
        _ ask: (UnsafePointer<UnsafePointer<CChar>?>?, Int) -> UnsafeMutablePointer<CChar>?
    ) -> [LevelFeature] {
        let result: UnsafeMutablePointer<CChar>?
        if let layers {
            guard !layers.isEmpty else { return [] }
            let names = layers.map { strdup($0) }
            defer { names.forEach { free($0) } }
            let pointers = names.map { UnsafePointer($0) }
            result = pointers.withUnsafeBufferPointer { ask($0.baseAddress, $0.count) }
        } else {
            result = ask(nil, 0)
        }
        guard let result else { return [] }
        defer { lvl_string_free(result) }
        let json = try? JSONSerialization.jsonObject(with: Data(String(cString: result).utf8))
        return LevelFeature.list(json: json)
    }

    // MARK: Rendering

    /// Renders the map once everything in view has loaded (or after `timeout` seconds) and returns the picture.
    /// Runs off the main thread.
    public func snapshot(timeout: TimeInterval = 10) async -> LevelSnapshot? {
        let handle = self.handle
        let ms = UInt32(max(0, min(timeout * 1000, Double(UInt32.max))))
        return await Task.detached(priority: .userInitiated) { () -> LevelSnapshot? in
            var image = LvlImage(width: 0, height: 0, rgba: nil, len: 0, complete: false)
            guard lvl_map_snapshot(handle.pointer, ms, &image) else { return nil }
            defer { lvl_image_free(&image) }
            guard let rgba = image.rgba else { return nil }
            let data = Data(bytes: rgba, count: image.len) as CFData
            guard let provider = CGDataProvider(data: data),
                  let cgImage = CGImage(
                      width: Int(image.width), height: Int(image.height), bitsPerComponent: 8, bitsPerPixel: 32,
                      bytesPerRow: Int(image.width) * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                      bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                      provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent
                  )
            else { return nil }
            return LevelSnapshot(image: cgImage, complete: image.complete)
        }.value
    }

    override public func didMoveToWindow() {
        super.didMoveToWindow()
        if let window {
            contentScaleFactor = window.screen.scale
            setNeedsLayout()
            follower.wake()
        } else {
            follower.stop()
            if attached {
                lvl_map_surface_detach(handle.pointer)
                attached = false
            }
        }
    }

    override public func layoutSubviews() {
        super.layoutSubviews()
        guard window != nil else { return }
        let scale = contentScaleFactor
        let width = UInt32(max(1, (bounds.width * scale).rounded()))
        let height = UInt32(max(1, (bounds.height * scale).rounded()))
        if !attached {
            let layer = Unmanaged.passUnretained(self.layer).toOpaque()
            lvl_map_surface_attach(handle.pointer, layer, width, height, Float(scale))
            attached = true
        } else if (width, height) != pixelSize {
            lvl_map_surface_resize(handle.pointer, width, height, Float(scale))
            follower.wake()
        }
        pixelSize = (width, height)
    }

    private func applyBackground() {
        guard let color = mapBackgroundColor else { return }
        backgroundColor = color
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        color.getRed(&r, green: &g, blue: &b, alpha: &a)
        lvl_map_set_background(handle.pointer, Float(r), Float(g), Float(b), Float(a))
    }

    // MARK: Gestures

    private func installGestures() {
        let pan = UIPanGestureRecognizer(target: self, action: #selector(handlePan))
        // Trackpad and mouse scrolling pan too, as in Apple Maps.
        pan.allowedScrollTypesMask = .all
        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch))
        let rotate = UIRotationGestureRecognizer(target: self, action: #selector(handleRotate))
        let doubleTap = UITapGestureRecognizer(target: self, action: #selector(handleTap))
        doubleTap.numberOfTapsRequired = 2
        let twoFingerTap = UITapGestureRecognizer(target: self, action: #selector(handleTap))
        twoFingerTap.numberOfTouchesRequired = 2
        let tap = UITapGestureRecognizer(target: self, action: #selector(handleTap))
        tap.require(toFail: doubleTap)
        // Tap, then hold and drag: one-finger zoom. A quick second tap is a double tap instead, and a plain drag is
        // a pan.
        let quickZoom = UILongPressGestureRecognizer(target: self, action: #selector(handleQuickZoom))
        quickZoom.numberOfTapsRequired = 1
        quickZoom.minimumPressDuration = 0
        quickZoom.require(toFail: doubleTap)
        pan.require(toFail: quickZoom)
        let longPress = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress))
        discreteRecognizers = [doubleTap, twoFingerTap, tap, longPress]
        for recognizer in [pan, pinch, rotate, doubleTap, twoFingerTap, tap, quickZoom, longPress] as [UIGestureRecognizer] {
            recognizer.delegate = self
            addGestureRecognizer(recognizer)
        }
    }

    public func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer
    ) -> Bool {
        // The engine combines pan, pinch and rotation itself; they all run together.
        let continuous: (UIGestureRecognizer) -> Bool = {
            $0 is UIPanGestureRecognizer || $0 is UIPinchGestureRecognizer || $0 is UIRotationGestureRecognizer
        }
        return continuous(gestureRecognizer) && continuous(other)
    }

    public func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
        // Taps and long presses on a view marker are the view's own; a drag that starts on one still pans the map.
        guard discreteRecognizers.contains(where: { $0 === gestureRecognizer }), let view = touch.view else { return true }
        return !view.isDescendant(of: markerLayer)
    }

    override public func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesBegan(touches, with: event)
        guard let point = touches.first?.location(in: self) else { return }
        // A finger on the map stops a fling at once, as UIScrollView does.
        send(LVL_GESTURE_KIND_TOUCH_DOWN, .changed, at: point)
    }

    @objc private func handlePan(_ r: UIPanGestureRecognizer) {
        let translation = r.translation(in: self)
        let velocity = r.velocity(in: self)
        send(LVL_GESTURE_KIND_PAN, r.state, at: r.location(in: self), tx: translation.x, ty: translation.y,
             vx: velocity.x, vy: velocity.y)
    }

    @objc private func handlePinch(_ r: UIPinchGestureRecognizer) {
        send(LVL_GESTURE_KIND_PINCH, r.state, at: r.location(in: self), vx: r.velocity, value: r.scale)
    }

    @objc private func handleRotate(_ r: UIRotationGestureRecognizer) {
        send(LVL_GESTURE_KIND_ROTATE, r.state, at: r.location(in: self), vx: r.velocity, value: r.rotation)
    }

    @objc private func handleQuickZoom(_ r: UILongPressGestureRecognizer) {
        send(LVL_GESTURE_KIND_ONE_FINGER_ZOOM, r.state, at: r.location(in: self))
    }

    @objc private func handleLongPress(_ r: UILongPressGestureRecognizer) {
        send(LVL_GESTURE_KIND_LONG_PRESS, r.state, at: r.location(in: self))
    }

    @objc private func handleTap(_ r: UITapGestureRecognizer) {
        send(LVL_GESTURE_KIND_TAP, r.state, at: r.location(in: self), taps: UInt8(r.numberOfTapsRequired),
             touches: UInt8(r.numberOfTouchesRequired))
    }

    private func send(
        _ kind: LvlGestureKind, _ state: UIGestureRecognizer.State, at point: CGPoint,
        tx: CGFloat = 0, ty: CGFloat = 0, vx: CGFloat = 0, vy: CGFloat = 0, value: CGFloat = 0,
        taps: UInt8 = 0, touches: UInt8 = 0
    ) {
        let phase: LvlGesturePhase
        switch state {
        case .began: phase = LVL_GESTURE_PHASE_BEGAN
        case .changed: phase = LVL_GESTURE_PHASE_CHANGED
        case .ended: phase = LVL_GESTURE_PHASE_ENDED
        case .cancelled, .failed: phase = LVL_GESTURE_PHASE_CANCELLED
        default: return
        }
        var gesture = LvlGesture(
            kind: kind, phase: phase, x: point.x, y: point.y, tx: tx, ty: ty, vx: vx, vy: vy, value: value,
            taps: taps, touches: touches
        )
        lvl_map_gesture(handle.pointer, &gesture, lvl_clock_now_ns())
        follower.wake()
    }
}

/// The layer view markers live in: it takes only the touches that land on a marker, so the rest reach the map.
final class MarkerLayerView: UIView {
    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        subviews.contains { !$0.isHidden && $0.alpha > 0.01 && $0.point(inside: convert(point, to: $0), with: event) }
    }
}
