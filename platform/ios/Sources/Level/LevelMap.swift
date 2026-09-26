import CoreLocation
import Observation
import SwiftUI
import UIKit

/// A Level map in SwiftUI, with the app's markers on it:
///
/// ```swift
/// @State private var map = LevelMapController(camera: portland)
///
/// LevelMap(controller: map, theme: colorScheme == .dark ? "dark" : nil) {
///     LevelMarker(powells, icon: .vector(pin), placement: LevelMarkerPlacement(anchor: CGPoint(x: 0.5, y: 1)))
///     LevelMarkerView(station) { StationBadge(station) }
///     for pin in pins {
///         LevelMarker(pin.coordinate, icon: .vector(pin)).id(pin.id)
///     }
/// }
/// ```
///
/// `controller` moves the camera and reads it back; without one the map starts at `camera` and the user moves it.
///
/// `theme` picks one of the style's themes (nil: its base palette); changing it cross-fades every colour. A style with
/// errors isn't shown: `onStyleError` gets every problem found (they're logged when it's nil).
///
/// Labels show place names in `language` (a BCP 47 tag; the user's preferred language by default) where the map data
/// has them, else in English, else in the local script; nil has no preference (English first).
///
/// Content is matched from one update to the next by where it is in the builder (as SwiftUI views are), or by `id`
/// where given: a view marker that stays keeps its state.
public struct LevelMap: UIViewRepresentable {
    private let controller: LevelMapController?
    private let camera: LevelCamera
    private let style: LevelStyle
    private let theme: String?
    private let language: String?
    private let background: Color?
    private let onTap: ((LevelMapTap) -> Void)?
    private let onLongPress: ((LevelMapTap) -> Void)?
    private let onStyleError: ((String) -> Void)?
    private let items: [LevelMapItem]

    public init(controller: LevelMapController? = nil, camera: LevelCamera = .world, style: LevelStyle = .light,
                theme: String? = nil, language: String? = Locale.preferredLanguages.first, background: Color? = nil,
                onTap: ((LevelMapTap) -> Void)? = nil, onLongPress: ((LevelMapTap) -> Void)? = nil,
                onStyleError: ((String) -> Void)? = nil,
                @LevelMapContentBuilder content: () -> [LevelMapItem]) {
        self.init(controller: controller, camera: camera, style: style, theme: theme, language: language,
                  background: background, onTap: onTap, onLongPress: onLongPress, onStyleError: onStyleError,
                  items: content())
    }

    /// A map with nothing of the app's on it.
    public init(controller: LevelMapController? = nil, camera: LevelCamera = .world, style: LevelStyle = .light,
                theme: String? = nil, language: String? = Locale.preferredLanguages.first, background: Color? = nil,
                onTap: ((LevelMapTap) -> Void)? = nil, onLongPress: ((LevelMapTap) -> Void)? = nil,
                onStyleError: ((String) -> Void)? = nil) {
        self.init(controller: controller, camera: camera, style: style, theme: theme, language: language,
                  background: background, onTap: onTap, onLongPress: onLongPress, onStyleError: onStyleError,
                  items: [])
    }

    private init(controller: LevelMapController?, camera: LevelCamera, style: LevelStyle, theme: String?,
                 language: String?, background: Color?, onTap: ((LevelMapTap) -> Void)?,
                 onLongPress: ((LevelMapTap) -> Void)?, onStyleError: ((String) -> Void)?, items: [LevelMapItem]) {
        self.controller = controller
        self.camera = camera
        self.style = style
        self.theme = theme
        self.language = language
        self.background = background
        self.onTap = onTap
        self.onLongPress = onLongPress
        self.onStyleError = onStyleError
        self.items = items
    }

    public func makeUIView(context: Context) -> LevelMapView {
        let view = LevelMapView(camera: controller?.camera ?? camera, style: style, theme: theme, language: language)
        controller?.attach(view)
        return view
    }

    public func updateUIView(_ view: LevelMapView, context: Context) {
        if let controller, view.controller !== controller { controller.attach(view) }
        view.onStyleError = onStyleError
        view.onTap = onTap
        view.onLongPress = onLongPress
        view.language = language
        if view.style != style { view.style = style }
        view.setTheme(theme, animated: !context.transaction.disablesAnimations)
        view.mapBackgroundColor = background.map { UIColor($0) }
        view.show(items, environment: context.environment)
    }

    public static func dismantleUIView(_ view: LevelMapView, coordinator: ()) {
        view.show([], environment: EnvironmentValues())
    }
}

/// A map's camera for SwiftUI: keep one in `@State`, hand it to `LevelMap`, and move the map with it. `camera` and
/// `isMoving` follow the map (observable, so views reading them update as it moves).
@MainActor
@Observable
public final class LevelMapController {
    /// The camera now.
    public private(set) var camera: LevelCamera
    /// A gesture, momentum or an animation is moving the camera.
    public private(set) var isMoving = false
    @ObservationIgnored private weak var view: LevelMapView?

    public init(camera: LevelCamera = .world) {
        self.camera = camera
    }

    /// Moves the camera at once. Before the map is shown, sets where it starts.
    public func jump(to camera: LevelCamera) {
        guard let view else {
            self.camera = camera
            return
        }
        view.jump(to: camera)
    }

    /// Eases to `camera` over `duration` seconds (0: the platform's default). Before the map is shown, it starts there.
    public func ease(to camera: LevelCamera, duration: TimeInterval = 0) {
        guard let view else {
            self.camera = camera
            return
        }
        view.ease(to: camera, duration: duration)
    }

    /// Flies to `camera`, zooming out and back in for long distances. Before the map is shown, it starts there.
    public func fly(to camera: LevelCamera, duration: TimeInterval = 0) {
        guard let view else {
            self.camera = camera
            return
        }
        view.fly(to: camera, duration: duration)
    }

    /// Fits `bounds` in the view (see `LevelMapView.fit`). Needs the map shown.
    public func fit(_ bounds: LevelBounds, padding: UIEdgeInsets = .zero, transition: LevelCameraTransition = .ease,
                    duration: TimeInterval = 0) {
        view?.fit(bounds, padding: padding, transition: transition, duration: duration)
    }

    /// Fits `coordinates` in the view (see `LevelMapView.fit`). Needs the map shown.
    public func fit(_ coordinates: [CLLocationCoordinate2D], padding: UIEdgeInsets = .zero,
                    transition: LevelCameraTransition = .ease, duration: TimeInterval = 0) {
        view?.fit(coordinates, padding: padding, transition: transition, duration: duration)
    }

    /// Stops any animation or fling where it is.
    public func cancelAnimations() {
        view?.cancelAnimations()
    }

    /// Where `coordinate` is in the map's view now (nil before it's shown, or behind the camera).
    public func point(for coordinate: CLLocationCoordinate2D) -> CGPoint? {
        view?.point(for: coordinate)
    }

    /// The point on the map at `point` in its view (nil before it's shown, or above the horizon).
    public func coordinate(for point: CGPoint) -> CLLocationCoordinate2D? {
        view?.coordinate(for: point)
    }

    func attach(_ view: LevelMapView) {
        self.view?.controller = nil
        self.view = view
        view.controller = self
        refresh(from: view)
    }

    func refresh(from view: LevelMapView) {
        let now = view.camera
        if now != camera { camera = now }
    }

    func cameraChanged(_ view: LevelMapView, reason: LevelCameraChangeReason) {
        refresh(from: view)
        if !isMoving { isMoving = true }
    }

    func cameraIdle(_ view: LevelMapView) {
        refresh(from: view)
        if isMoving { isMoving = false }
    }
}

/// A view marker for `LevelMap`: `content` on the map at `coordinate`, a live SwiftUI view with its own state,
/// animation, gestures and accessibility. It moves exactly with the map: the map's frame and the view's place reach
/// the screen in the same Core Animation transaction. It's sized to fit its content. View markers are above icon
/// markers.
@MainActor
public struct LevelMarkerView<Content: View> {
    public var coordinate: CLLocationCoordinate2D
    public var placement: LevelMarkerPlacement
    let content: Content

    public init(_ coordinate: CLLocationCoordinate2D, placement: LevelMarkerPlacement = LevelMarkerPlacement(),
                @ViewBuilder content: () -> Content) {
        self.coordinate = coordinate
        self.placement = placement
        self.content = content()
    }

    /// This marker, known by `id` from one update to the next.
    public func id<ID: Hashable>(_ id: ID) -> LevelMapItem {
        item.id(id)
    }

    var item: LevelMapItem {
        LevelMapItem(kind: .view(coordinate: coordinate, placement: placement, content: AnyView(content)))
    }
}

extension LevelMarker {
    /// This marker, known by `id` from one update to the next.
    public func id<ID: Hashable>(_ id: ID) -> LevelMapItem {
        LevelMapItem(kind: .icon(self)).id(id)
    }
}

/// One thing a `LevelMap` shows: an icon marker or a view marker (see `LevelMapContentBuilder`).
public struct LevelMapItem {
    enum Kind {
        case icon(LevelMarker)
        case view(coordinate: CLLocationCoordinate2D, placement: LevelMarkerPlacement, content: AnyView)
    }

    let kind: Kind
    /// Where the item is in the builder, innermost last; an explicit `id` ends it.
    var path: [AnyHashable] = []
    var explicit = false

    init(kind: Kind) {
        self.kind = kind
    }

    /// This item, known by `id` from one update to the next (within the builder block it's in).
    public func id<ID: Hashable>(_ id: ID) -> LevelMapItem {
        var item = self
        item.path = [AnyHashable(id)]
        item.explicit = true
        return item
    }

    /// Nested in `scope`.
    func scoped(_ scope: AnyHashable) -> LevelMapItem {
        var item = self
        item.path.insert(scope, at: 0)
        return item
    }

    /// Its identity: where it is (or its `id`), and its kind.
    var key: AnyHashable {
        switch kind {
        case .icon: AnyHashable([AnyHashable("icon"), AnyHashable(path)])
        case .view: AnyHashable([AnyHashable("view"), AnyHashable(path)])
        }
    }
}

/// Builds a `LevelMap`'s content from `LevelMarker`s and `LevelMarkerView`s, with `if`, `switch` and `for`.
@MainActor
@resultBuilder
public enum LevelMapContentBuilder {
    public static func buildExpression(_ marker: LevelMarker) -> [LevelMapItem] {
        [LevelMapItem(kind: .icon(marker))]
    }

    public static func buildExpression<Content: View>(_ marker: LevelMarkerView<Content>) -> [LevelMapItem] {
        [marker.item]
    }

    public static func buildExpression(_ item: LevelMapItem) -> [LevelMapItem] {
        [item]
    }

    public static func buildExpression(_ items: [LevelMapItem]) -> [LevelMapItem] {
        items
    }

    public static func buildBlock(_ parts: [LevelMapItem]...) -> [LevelMapItem] {
        parts.enumerated().flatMap { index, part in part.map { $0.scoped(index) } }
    }

    public static func buildOptional(_ part: [LevelMapItem]?) -> [LevelMapItem] {
        (part ?? []).map { $0.scoped("some") }
    }

    public static func buildEither(first part: [LevelMapItem]) -> [LevelMapItem] {
        part.map { $0.scoped("first") }
    }

    public static func buildEither(second part: [LevelMapItem]) -> [LevelMapItem] {
        part.map { $0.scoped("second") }
    }

    /// A `for` loop's items: by their `id`s where given (so they keep their state as the data reorders), else by
    /// position.
    public static func buildArray(_ parts: [[LevelMapItem]]) -> [LevelMapItem] {
        parts.enumerated().flatMap { index, part in
            part.map { $0.explicit ? $0.scoped("id") : $0.scoped(index) }
        }
    }

    public static func buildLimitedAvailability(_ part: [LevelMapItem]) -> [LevelMapItem] {
        part
    }
}

/// A `LevelMap` item on its view.
struct ShownItem {
    let id: UInt64
    /// What the engine last got for an icon marker, to skip updates that change nothing.
    var icon: IconState?
}

/// An icon marker as the engine has it.
struct IconState: Equatable {
    var latitude: Double
    var longitude: Double
    var placement: LevelMarkerPlacement
    var scale: Double
    var tint: UIColor
    var opacity: Double
    var iconKey: MarkerIconKey?
    var name: String?
    var tappable: Bool
}

extension LevelMapView {
    /// Shows `items` (a `LevelMap`'s content): adds what's new, updates what stays, removes what went. View markers'
    /// content gets `environment`'s colour scheme, locale, layout direction and type size.
    func show(_ items: [LevelMapItem], environment: EnvironmentValues) {
        var seen = Set<AnyHashable>()
        for item in items {
            let key = item.key
            guard seen.insert(key).inserted else {
                markerLogger.error("two LevelMap items have the same id: \(String(describing: key), privacy: .public)")
                continue
            }
            switch item.kind {
            case .icon(let marker):
                showIcon(marker, key: key)
            case .view(let coordinate, let placement, let content):
                showView(coordinate, placement: placement, content: inheriting(content, environment), key: key)
            }
        }
        for (key, shown) in self.items where !seen.contains(key) {
            removeMarker(LevelMarkerID(rawValue: shown.id))
            self.items[key] = nil
        }
    }

    private func showIcon(_ marker: LevelMarker, key: AnyHashable) {
        let iconKey = MarkerIconKey(marker.icon, scale: displayScale)
        let state = IconState(
            latitude: marker.coordinate.latitude, longitude: marker.coordinate.longitude, placement: marker.placement,
            scale: marker.scale, tint: marker.tint, opacity: marker.opacity, iconKey: iconKey,
            name: iconKey == nil ? marker.icon.name : nil, tappable: marker.onTap != nil
        )
        if let shown = items[key] {
            iconTaps[shown.id] = marker.onTap
            guard shown.icon != state else { return }
            updateMarker(LevelMarkerID(rawValue: shown.id), marker)
            items[key]?.icon = state
        } else {
            let id = addMarker(marker)
            items[key] = ShownItem(id: id.rawValue, icon: state)
        }
    }

    private func showView(_ coordinate: CLLocationCoordinate2D, placement: LevelMarkerPlacement, content: AnyView,
                          key: AnyHashable) {
        if let shown = items[key], let host = markerViews[shown.id], let hosting = host.hosting {
            hosting.rootView = content
            let size = hosting.fittingSize
            let moved = host.coordinate.latitude != coordinate.latitude
                || host.coordinate.longitude != coordinate.longitude || host.placement != placement
            guard moved || size != host.size else { return }
            host.coordinate = coordinate
            host.placement = placement
            host.size = size
            submit(view: host, id: shown.id)
        } else {
            let hosting = MarkerHostingController(rootView: content)
            let host = MarkerHost(view: hosting.view, coordinate: coordinate, placement: placement)
            host.hosting = hosting
            host.size = hosting.fittingSize
            let id = add(host)
            hosting.onResize = { [weak self, weak host] size in
                guard let self, let host, host.size != size else { return }
                host.size = size
                self.submit(view: host, id: id)
            }
            items[key] = ShownItem(id: id, icon: nil)
        }
    }

    /// `content` with the parts of `environment` a hosted view doesn't get from its window.
    private func inheriting(_ content: AnyView, _ environment: EnvironmentValues) -> AnyView {
        AnyView(
            content
                .environment(\.colorScheme, environment.colorScheme)
                .environment(\.locale, environment.locale)
                .environment(\.layoutDirection, environment.layoutDirection)
                .environment(\.dynamicTypeSize, environment.dynamicTypeSize)
        )
    }
}

/// Hosts a SwiftUI view marker, and says when its content's size changes.
final class MarkerHostingController: UIHostingController<AnyView> {
    var onResize: (@MainActor (CGSize) -> Void)?

    override init(rootView: AnyView) {
        super.init(rootView: rootView)
        sizingOptions = [.preferredContentSize]
        view.backgroundColor = .clear
    }

    @available(*, unavailable)
    @MainActor required dynamic init?(coder: NSCoder) {
        fatalError("MarkerHostingController is created in code")
    }

    /// The content's own size.
    var fittingSize: CGSize {
        sizeThatFits(in: CGSize(width: CGFloat.infinity, height: CGFloat.infinity))
    }

    override var preferredContentSize: CGSize {
        didSet {
            if preferredContentSize != oldValue { onResize?(preferredContentSize) }
        }
    }
}
