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

    var native: LvlCamera {
        LvlCamera(
            lng: center.longitude, lat: center.latitude, zoom: zoom, bearing: bearing, pitch: pitch,
            padding_top: 0, padding_right: 0, padding_bottom: 0, padding_left: 0
        )
    }

    init(_ c: LvlCamera) {
        self.init(center: CLLocationCoordinate2D(latitude: c.lat, longitude: c.lng), zoom: c.zoom, bearing: c.bearing,
                  pitch: c.pitch)
    }
}

/// What a map draws: a style that ships with Level, or a Level Style document.
public enum LevelStyle: Equatable, Sendable {
    /// Level Light: a quiet, neutral base map. Its `dark` theme is Level Dark.
    case light
    /// A Level Style document (JSONC; see Level's `docs/STYLE.md`).
    case json(String)
}

private let styleLogger = Logger(subsystem: "com.monogon.level", category: "style")

/// A picture of a map, from `LevelMapView.snapshot(timeout:)`.
public struct LevelSnapshot: @unchecked Sendable {
    /// The pixels, at the map's size in pixels.
    public let image: CGImage
    /// Everything in view had loaded (false: the timeout came first).
    public let complete: Bool
}

/// Owns a native map; frees it when the view goes away.
private final class MapHandle: @unchecked Sendable {
    let pointer: OpaquePointer

    init(engine: OpaquePointer, camera: LevelCamera) {
        var native = camera.native
        guard let map = lvl_map_new(engine, &native) else { fatalError("lvl_map_new failed") }
        pointer = map
    }

    deinit {
        lvl_map_free(pointer)
    }
}

/// A Level map as a UIKit view. It renders into its own `CAMetalLayer`. Pans, pinches, rotation, double taps and
/// flings come from UIKit's recognisers and move the map through the engine, like every other platform.
@MainActor
public final class LevelMapView: UIView, UIGestureRecognizerDelegate {
    override public class var layerClass: AnyClass { CAMetalLayer.self }

    private let handle: MapHandle
    private var attached = false
    private var pixelSize: (width: UInt32, height: UInt32) = (0, 0)
    private var singleTap: UITapGestureRecognizer!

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

    /// The camera as of the last frame drawn.
    public var camera: LevelCamera {
        var native = LvlCamera()
        _ = lvl_map_camera(handle.pointer, &native)
        return LevelCamera(native)
    }

    /// Called with each confirmed single tap, in the view's coordinates.
    public var onTap: ((CGPoint) -> Void)?

    public init(frame: CGRect = .zero, camera: LevelCamera = .world, style: LevelStyle = .light,
                theme: String? = nil, language: String? = Locale.preferredLanguages.first,
                engine: LevelEngine = .shared) {
        handle = MapHandle(engine: engine.handle, camera: camera)
        self.style = style
        shownTheme = theme
        self.language = language
        super.init(frame: frame)
        isOpaque = true
        isMultipleTouchEnabled = true
        let layer = self.layer as! CAMetalLayer
        layer.isOpaque = true
        layer.framebufferOnly = true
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

    /// Moves the camera at once, stopping any animation or fling.
    public func jump(to camera: LevelCamera) {
        var native = camera.native
        lvl_map_jump_to(handle.pointer, &native)
    }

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
        } else if attached {
            lvl_map_surface_detach(handle.pointer)
            attached = false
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
        singleTap = tap
        // Tap, then hold and drag: one-finger zoom. A quick second tap is a double tap instead, and a plain drag is
        // a pan.
        let quickZoom = UILongPressGestureRecognizer(target: self, action: #selector(handleQuickZoom))
        quickZoom.numberOfTapsRequired = 1
        quickZoom.minimumPressDuration = 0
        quickZoom.require(toFail: doubleTap)
        pan.require(toFail: quickZoom)
        let longPress = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress))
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
        let point = r.location(in: self)
        send(LVL_GESTURE_KIND_TAP, r.state, at: point, taps: UInt8(r.numberOfTapsRequired),
             touches: UInt8(r.numberOfTouchesRequired))
        if r === singleTap { onTap?(point) }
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
    }
}
