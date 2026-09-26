import CoreLocation
import LevelCore
import os
import QuartzCore
import SwiftUI
import UIKit

let markerLogger = Logger(subsystem: "com.monogon.level", category: "markers")

/// A marker on a map, from `LevelMapView.addMarker(_:)` or `addMarkerView(_:at:placement:)`.
public struct LevelMarkerID: Hashable, Sendable {
    public let rawValue: UInt64
}

/// What an icon marker shows. Anything the app can draw works: an image, SVG path data, an icon registered with
/// `LevelEngine`, or a SwiftUI view drawn into an image.
public enum LevelMarkerIcon {
    /// The icon registered as `name` with `LevelEngine.addIcon` or `addSVGIcon`.
    case named(String)
    /// `image`, at its own size in points. `sdf`: see `LevelEngine.addIcon(_:image:sdf:)`.
    case image(UIImage, sdf: Bool = false)
    /// SVG path data, drawn at the screen's exact scale.
    case vector(LevelVectorIcon, sdf: Bool = false)
    /// A SwiftUI view drawn into an image once, and again whenever `key` changes.
    case rendered(key: AnyHashable, content: AnyView)

    /// The name of a `named` icon.
    var name: String? {
        if case .named(let name) = self { name } else { nil }
    }

    /// `content` drawn into an icon (a badge, an avatar, a price tag), again whenever `key` changes. For UI that
    /// animates or takes touches itself, use a view marker.
    @MainActor
    public static func view<Content: View>(key: AnyHashable, @ViewBuilder content: () -> Content) -> LevelMarkerIcon {
        .rendered(key: key, content: AnyView(content()))
    }
}

/// Where a marker sits and how it behaves among labels and other markers.
public struct LevelMarkerPlacement: Equatable, Sendable {
    /// The point of the marker on its coordinate, as fractions of its size from the top-left: (0.5, 1) is the bottom
    /// centre, a pin's tip.
    public var anchor: CGPoint
    /// Points the marker moves on screen after anchoring, y down.
    public var offset: CGVector
    /// Degrees clockwise around the coordinate: from the top of the screen, or from north with `rotatesWithMap`.
    public var rotation: Double
    public var rotatesWithMap: Bool
    /// Markers with a higher `zIndex` are on top.
    public var zIndex: Int
    public var isHidden: Bool
    /// Labels keep clear of the marker.
    public var blocksLabels: Bool
    /// With a priority, the marker hides (fading out) where it would overlap a marker with a higher one, which
    /// declutters crowded markers.
    public var collisionPriority: Double?

    public init(anchor: CGPoint = CGPoint(x: 0.5, y: 0.5), offset: CGVector = .zero, rotation: Double = 0,
                rotatesWithMap: Bool = false, zIndex: Int = 0, isHidden: Bool = false, blocksLabels: Bool = true,
                collisionPriority: Double? = nil) {
        self.anchor = anchor
        self.offset = offset
        self.rotation = rotation
        self.rotatesWithMap = rotatesWithMap
        self.zIndex = zIndex
        self.isHidden = isHidden
        self.blocksLabels = blocksLabels
        self.collisionPriority = collisionPriority
    }

    /// Writes the placement into a native marker.
    func fill(_ m: inout LvlMarker) {
        m.anchor_x = Float(anchor.x)
        m.anchor_y = Float(anchor.y)
        m.offset_x = Float(offset.dx)
        m.offset_y = Float(offset.dy)
        m.rotation = Float(rotation)
        m.rotate_with_map = rotatesWithMap
        m.z_index = Int32(clamping: zIndex)
        m.visible = !isHidden
        m.blocks_labels = blocksLabels
        m.collides = collisionPriority != nil
        m.collision_priority = Float(collisionPriority ?? 0)
    }
}

/// An icon marker: the engine draws `icon` in the map's own frame, above every label, so it never lags behind the map,
/// and hundreds cost almost nothing.
public struct LevelMarker {
    public var coordinate: CLLocationCoordinate2D
    public var icon: LevelMarkerIcon
    public var placement: LevelMarkerPlacement
    /// Multiplies the icon's size.
    public var scale: Double
    /// Colours SDF icons.
    public var tint: UIColor
    public var opacity: Double
    /// Makes the marker take taps (which then aren't map taps).
    public var onTap: (() -> Void)?

    public init(_ coordinate: CLLocationCoordinate2D, icon: LevelMarkerIcon,
                placement: LevelMarkerPlacement = LevelMarkerPlacement(), scale: Double = 1, tint: UIColor = .black,
                opacity: Double = 1, onTap: (() -> Void)? = nil) {
        self.coordinate = coordinate
        self.icon = icon
        self.placement = placement
        self.scale = scale
        self.tint = tint
        self.opacity = opacity
        self.onTap = onTap
    }
}

extension LevelMapView {
    /// Adds an icon marker.
    @discardableResult
    public func addMarker(_ marker: LevelMarker) -> LevelMarkerID {
        let (name, key) = engine.acquireIcon(marker.icon, scale: displayScale)
        let id = submit(icon: marker, name: name, to: nil)
        markerIcons[id] = key
        iconTaps[id] = marker.onTap
        return LevelMarkerID(rawValue: id)
    }

    /// Changes an icon marker: moves, restyles, shows or hides it.
    public func updateMarker(_ id: LevelMarkerID, _ marker: LevelMarker) {
        guard markerViews[id.rawValue] == nil else { return }
        // The new icon first, so an icon both use isn't dropped and made again.
        let (name, key) = engine.acquireIcon(marker.icon, scale: displayScale)
        engine.releaseIcon(markerIcons[id.rawValue])
        markerIcons[id.rawValue] = key
        _ = submit(icon: marker, name: name, to: id.rawValue)
        iconTaps[id.rawValue] = marker.onTap
    }

    /// Adds `view` as a marker at `coordinate`: any UIKit view, with its own touches, animation and accessibility.
    /// The map places it every frame, with the same camera it draws that frame with, so it moves with the map. Its
    /// size is its bounds' size (call `updateMarkerView` after resizing it).
    @discardableResult
    public func addMarkerView(_ view: UIView, at coordinate: CLLocationCoordinate2D,
                              placement: LevelMarkerPlacement = LevelMarkerPlacement()) -> LevelMarkerID {
        let host = MarkerHost(view: view, coordinate: coordinate, placement: placement)
        host.size = view.bounds.size
        return LevelMarkerID(rawValue: add(host))
    }

    /// Moves or changes a view marker, and takes its view's new size.
    public func updateMarkerView(_ id: LevelMarkerID, at coordinate: CLLocationCoordinate2D,
                                 placement: LevelMarkerPlacement) {
        guard let host = markerViews[id.rawValue] else { return }
        host.coordinate = coordinate
        host.placement = placement
        if host.hosting == nil { host.size = host.view.bounds.size }
        submit(view: host, id: id.rawValue)
    }

    /// Removes a marker of either kind.
    public func removeMarker(_ id: LevelMarkerID) {
        _ = lvl_map_remove_marker(handle.pointer, id.rawValue)
        if let host = markerViews.removeValue(forKey: id.rawValue) {
            host.view.removeFromSuperview()
            // The last view marker gone: the map paces its own frames again.
            follower.wake()
        }
        iconTaps[id.rawValue] = nil
        engine.releaseIcon(markerIcons.removeValue(forKey: id.rawValue))
    }

    /// The screen's scale, for icons drawn from views.
    var displayScale: CGFloat {
        if let window { return window.screen.scale }
        return traitCollection.displayScale > 0 ? traitCollection.displayScale : 2
    }

    /// Adds (`id` nil) or replaces an icon marker; returns its id.
    private func submit(icon marker: LevelMarker, name: String?, to id: UInt64?) -> UInt64 {
        (name ?? "").withCString { name in
            let c = marker.coordinate
            var m = lvl_marker_icon(c.longitude, c.latitude, name)
            marker.placement.fill(&m)
            m.icon_scale = Float(marker.scale)
            m.icon_color = srgb(marker.tint)
            m.opacity = Float(marker.opacity)
            m.clickable = marker.onTap != nil
            if let id {
                _ = lvl_map_update_marker(handle.pointer, id, &m)
                return id
            }
            return lvl_map_add_marker(handle.pointer, &m)
        }
    }

    /// Adds a view marker's host.
    func add(_ host: MarkerHost) -> UInt64 {
        var m = native(host)
        let id = lvl_map_add_marker(handle.pointer, &m)
        host.view.alpha = 0
        markerLayer.addSubview(host.view)
        markerViews[id] = host
        host.sized = host.size != .zero
        follower.orderChanged = true
        follower.wake()
        return id
    }

    /// Tells the engine a view marker changed (moved, restyled, resized).
    func submit(view host: MarkerHost, id: UInt64) {
        var m = native(host)
        _ = lvl_map_update_marker(handle.pointer, id, &m)
        host.sized = host.size != .zero
        follower.orderChanged = true
        follower.wake()
    }

    private func native(_ host: MarkerHost) -> LvlMarker {
        let c = host.coordinate
        var m = lvl_marker_view(c.longitude, c.latitude, Float(host.size.width), Float(host.size.height))
        host.placement.fill(&m)
        m.clickable = false
        return m
    }
}

/// `color` as straight sRGB components, 0–1.
private func srgb(_ color: UIColor) -> (Float, Float, Float, Float) {
    guard let space = CGColorSpace(name: CGColorSpace.sRGB),
          let converted = color.cgColor.converted(to: space, intent: .defaultIntent, options: nil),
          let c = converted.components, c.count >= 4 else { return (0, 0, 0, 1) }
    return (Float(c[0]), Float(c[1]), Float(c[2]), Float(c[3]))
}

/// A view marker: the app's view (or a SwiftUI view's hosting view) and where it goes.
@MainActor
final class MarkerHost {
    let view: UIView
    var coordinate: CLLocationCoordinate2D
    var placement: LevelMarkerPlacement
    /// The size the engine places it with.
    var size: CGSize = .zero
    /// The engine knows its size. Until then it would place the view as if it had none, off its anchor, so it stays
    /// hidden.
    var sized = false
    /// A SwiftUI marker's hosting controller.
    var hosting: MarkerHostingController?
    private var shown: (center: CGPoint, rotation: CGFloat, alpha: CGFloat)?

    init(view: UIView, coordinate: CLLocationCoordinate2D, placement: LevelMarkerPlacement) {
        self.view = view
        self.coordinate = coordinate
        self.placement = placement
    }

    /// Puts the view where the engine says; returns whether it moved.
    func apply(_ place: LvlMarkerPlace) -> Bool {
        let (w, h) = (size.width, size.height)
        let a = placement.anchor, o = placement.offset
        // The view turns around the marker's coordinate: its anchor point is there.
        let turn = CGPoint(x: w > 0 ? (a.x * w - o.dx) / w : 0.5, y: h > 0 ? (a.y * h - o.dy) / h : 0.5)
        let center = CGPoint(x: CGFloat(place.x) + a.x * w - o.dx, y: CGFloat(place.y) + a.y * h - o.dy)
        let rotation = CGFloat(place.rotation) * .pi / 180
        let alpha = sized ? CGFloat(place.opacity) : 0
        if let shown, shown.center == center, shown.rotation == rotation, shown.alpha == alpha { return false }
        shown = (center, rotation, alpha)
        if hosting != nil, view.bounds.size != size { view.bounds = CGRect(origin: .zero, size: size) }
        if view.layer.anchorPoint != turn { view.layer.anchorPoint = turn }
        view.center = center
        view.transform = rotation == 0 ? .identity : CGAffineTransform(rotationAngle: rotation)
        view.alpha = alpha
        view.isHidden = alpha == 0
        return true
    }
}

/// Moves a map's view markers every frame something may move them, asking the engine where they are for the frame's
/// target time: the one the map draws that frame for. While nothing changes it pauses, costing no wakeups.
///
/// Placing the views for the map's frame isn't enough: a Metal layer's frames reach the screen apart from the views'
/// Core Animation transactions. So while view markers are shown, the map's frames are drawn for this follower's
/// frames (the map is host-paced): each tick starts the map's frame for its time, which the GPU thread draws while
/// the views are placed, and presents it in the same transaction as the views' new places (`presentsWithTransaction`).
@MainActor
final class MarkerFollower {
    private unowned let map: LevelMapView
    private var link: CADisplayLink?
    private var places: [LvlMarkerPlace] = []
    private var quiet = 0
    /// The map's frames are drawn for this follower's.
    private var hostPaced = false
    /// The map wanted another frame when its last one was drawn (it's moving or loading).
    private var mapWantsMore = false
    /// Markers came, went or changed their z-order: the views' order is checked on the next frame.
    var orderChanged = false

    init(map: LevelMapView) {
        self.map = map
    }

    /// Something may move the view markers, or the map wants a frame: follow them until they settle.
    func wake() {
        quiet = 0
        updatePacing()
        guard !map.markerViews.isEmpty, map.window != nil else { return }
        if link == nil {
            let link = CADisplayLink(target: DisplayLinkTarget(self), selector: #selector(DisplayLinkTarget.tick(_:)))
            link.preferredFrameRateRange = CAFrameRateRange(minimum: 80, maximum: 120, preferred: 120)
            link.add(to: .main, forMode: .common)
            self.link = link
        }
        link?.isPaused = false
    }

    func stop() {
        link?.invalidate()
        link = nil
        updatePacing()
    }

    /// The map's frames are this follower's while view markers are shown on a map that can present with its host.
    private func updatePacing() {
        let pointer = map.handle.pointer
        let sync = !map.markerViews.isEmpty && map.window != nil && lvl_map_can_present_with_host(pointer)
        guard sync != hostPaced else { return }
        hostPaced = sync
        mapWantsMore = sync
        lvl_map_set_host_paced(pointer, sync)
    }

    func tick(_ link: CADisplayLink) {
        let time = UInt64(max(0, link.targetTimestamp) * 1_000_000_000)
        let pointer = map.handle.pointer
        updatePacing()
        // The map's frame for the same time, drawn on the GPU thread while the views are placed.
        let begun = hostPaced && lvl_map_host_frame_begin(pointer, time)
        var count = 0
        repeat {
            if places.count < max(count, map.markerViews.count, 8) {
                places = Array(repeating: LvlMarkerPlace(), count: max(count, map.markerViews.count, 8) * 2)
            }
            count = places.withUnsafeMutableBufferPointer {
                lvl_map_marker_layout(pointer, time, $0.baseAddress, $0.count)
            }
        } while count > places.count
        var moved = false
        for place in places[0..<count] {
            if let host = map.markerViews[place.id] { moved = host.apply(place) || moved }
        }
        if orderChanged {
            orderChanged = false
            // Bottom first, as the engine lists them.
            let order = places[0..<count].compactMap { map.markerViews[$0.id]?.view }
            if order != map.markerLayer.subviews { order.forEach { map.markerLayer.bringSubviewToFront($0) } }
        }
        if begun {
            // Presented in this transaction, with the views' places.
            mapWantsMore = lvl_map_host_frame_finish(pointer) & 2 != 0
        }
        if moved || map.isMoving || (hostPaced && mapWantsMore) {
            quiet = 0
        } else {
            // Two quiet frames in a row (an animation's first frame may not move yet): nothing moves, so pause.
            quiet += 1
            if quiet >= 2 { link.isPaused = true }
        }
    }
}

/// A display link's target that doesn't keep its follower alive.
@MainActor
private final class DisplayLinkTarget: NSObject {
    private weak var follower: MarkerFollower?

    init(_ follower: MarkerFollower) {
        self.follower = follower
    }

    @objc func tick(_ link: CADisplayLink) {
        guard let follower else {
            link.invalidate()
            return
        }
        follower.tick(link)
    }
}

/// What a marker icon was made from, to share one registered icon among the markers that show it.
enum MarkerIconKey: Hashable {
    case image(ObjectIdentifier, sdf: Bool)
    case vector(LevelVectorIcon, sdf: Bool)
    case rendered(AnyHashable, scale: CGFloat)

    /// The key of `icon` drawn at `scale`; nil for a named icon (the app registered it).
    init?(_ icon: LevelMarkerIcon, scale: CGFloat) {
        switch icon {
        case .named: return nil
        case .image(let image, let sdf): self = .image(ObjectIdentifier(image), sdf: sdf)
        case .vector(let vector, let sdf): self = .vector(vector, sdf: sdf)
        case .rendered(let id, _): self = .rendered(id, scale: scale)
        }
    }
}

/// An icon registered for markers, and how many use it.
final class SharedIcon {
    let name: String
    var users = 0
    /// Keeps an image alive while its identity is the key.
    let image: UIImage?

    init(name: String, image: UIImage?) {
        self.name = name
        self.image = image
    }
}

extension LevelEngine {
    /// The name of the icon showing `icon`, registering it if no marker uses it yet, and its key (nil for a named
    /// icon, which the app registered). The name is nil when the icon can't be made (logged).
    func acquireIcon(_ icon: LevelMarkerIcon, scale: CGFloat) -> (String?, MarkerIconKey?) {
        guard let key = MarkerIconKey(icon, scale: scale) else { return (icon.name, nil) }
        if let shared = sharedIcons[key] {
            shared.users += 1
            return (shared.name, key)
        }
        let name = newIconName()
        var image: UIImage?
        do {
            switch icon {
            case .named: break
            case .image(let picture, let sdf):
                image = picture
                try addIcon(name, image: picture, sdf: sdf)
            case .vector(let vector, let sdf):
                try addIcon(name, vector: vector, sdf: sdf)
            case .rendered(_, let content):
                let renderer = ImageRenderer(content: content)
                renderer.scale = scale
                guard let picture = renderer.uiImage else { throw LevelError(description: "the view drew nothing") }
                try addIcon(name, image: picture)
            }
        } catch {
            markerLogger.error("marker icon not made: \(String(describing: error), privacy: .public)")
            return (nil, nil)
        }
        let shared = SharedIcon(name: name, image: image)
        shared.users = 1
        sharedIcons[key] = shared
        return (name, key)
    }

    /// One marker fewer uses the icon of `key`: the last one removes it.
    func releaseIcon(_ key: MarkerIconKey?) {
        guard let key, let shared = sharedIcons[key] else { return }
        shared.users -= 1
        if shared.users == 0 {
            sharedIcons[key] = nil
            removeIcon(shared.name)
        }
    }
}
