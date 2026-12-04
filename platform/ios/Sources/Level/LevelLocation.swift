import CoreLocation
import LevelCore
import UIKit

/// Where the user is, for the location puck (`LevelMapView.location`, `LevelLocationPuck`).
public struct LevelLocation: Equatable, Sendable {
    public var coordinate: CLLocationCoordinate2D
    /// How far off `coordinate` may be, in metres: the radius of the accuracy circle. nil draws no circle.
    public var accuracy: CLLocationDistance?
    /// The direction the user faces or moves, in degrees clockwise from true north. nil draws no heading.
    public var heading: CLLocationDirection?

    public init(_ coordinate: CLLocationCoordinate2D, accuracy: CLLocationDistance? = nil,
                heading: CLLocationDirection? = nil) {
        self.coordinate = coordinate
        self.accuracy = accuracy
        self.heading = heading
    }

    /// From a location fix: its horizontal accuracy and its course, where they're valid. For the way the device
    /// faces instead, set `heading` from a `CLHeading`'s `trueHeading`.
    public init(_ location: CLLocation) {
        self.init(location.coordinate,
                  accuracy: location.horizontalAccuracy >= 0 ? location.horizontalAccuracy : nil,
                  heading: location.course >= 0 ? location.course : nil)
    }

    public static func == (a: LevelLocation, b: LevelLocation) -> Bool {
        a.coordinate.latitude == b.coordinate.latitude && a.coordinate.longitude == b.coordinate.longitude
            && a.accuracy == b.accuracy && a.heading == b.heading
    }
}

/// How the location puck looks. The defaults are Level's own puck: a blue dot in a white ring with a soft shadow, a
/// translucent blue accuracy circle, and a blue heading cone that fades out.
///
/// The dot is `dotRadius` points of `dotColor` inside a ring `ringWidth` wide of `ringColor`, with a halo of
/// `haloColor` reaching about `haloWidth` past the ring (the ring's disc blurred by a Gaussian of σ = half of it). The
/// accuracy circle lies flat on the map, filled with `accuracyFill` and edged by a line `accuracyStrokeWidth` wide of
/// `accuracyStroke`. The heading cone is `headingSpread` degrees wide and `headingLength` long, `headingColor` at the
/// dot.
///
/// `dotIcon` replaces the dot, ring and halo: drawn upright, centred on the location. `headingIcon` replaces the cone:
/// centred on the location, turned so that its top points along the heading. SDF icons are tinted by `dotColor` and
/// `headingColor`.
public struct LevelPuckStyle {
    public var dotColor: UIColor
    public var dotRadius: CGFloat
    public var ringColor: UIColor
    public var ringWidth: CGFloat
    public var haloColor: UIColor
    public var haloWidth: CGFloat
    public var accuracyFill: UIColor
    public var accuracyStroke: UIColor
    public var accuracyStrokeWidth: CGFloat
    public var headingColor: UIColor
    public var headingLength: CGFloat
    /// Degrees.
    public var headingSpread: Double
    public var dotIcon: LevelMarkerIcon?
    public var headingIcon: LevelMarkerIcon?

    public init(dotColor: UIColor = UIColor(red: 0.122, green: 0.435, blue: 0.922, alpha: 1), dotRadius: CGFloat = 6,
                ringColor: UIColor = .white, ringWidth: CGFloat = 2.5,
                haloColor: UIColor = UIColor(white: 0, alpha: 0.3), haloWidth: CGFloat = 4,
                accuracyFill: UIColor = UIColor(red: 0.122, green: 0.435, blue: 0.922, alpha: 0.12),
                accuracyStroke: UIColor = UIColor(red: 0.122, green: 0.435, blue: 0.922, alpha: 0.4),
                accuracyStrokeWidth: CGFloat = 1,
                headingColor: UIColor = UIColor(red: 0.122, green: 0.435, blue: 0.922, alpha: 0.5),
                headingLength: CGFloat = 48, headingSpread: Double = 60, dotIcon: LevelMarkerIcon? = nil,
                headingIcon: LevelMarkerIcon? = nil) {
        self.dotColor = dotColor
        self.dotRadius = dotRadius
        self.ringColor = ringColor
        self.ringWidth = ringWidth
        self.haloColor = haloColor
        self.haloWidth = haloWidth
        self.accuracyFill = accuracyFill
        self.accuracyStroke = accuracyStroke
        self.accuracyStrokeWidth = accuracyStrokeWidth
        self.headingColor = headingColor
        self.headingLength = headingLength
        self.headingSpread = headingSpread
        self.dotIcon = dotIcon
        self.headingIcon = headingIcon
    }

    /// The style as the engine takes it, without the icons.
    var native: LvlPuckStyle {
        var s = lvl_puck_style()
        s.dot_color = srgb(dotColor)
        s.dot_radius = Float(dotRadius)
        s.ring_color = srgb(ringColor)
        s.ring_width = Float(ringWidth)
        s.halo_color = srgb(haloColor)
        s.halo_width = Float(haloWidth)
        s.accuracy_fill = srgb(accuracyFill)
        s.accuracy_stroke = srgb(accuracyStroke)
        s.accuracy_stroke_width = Float(accuracyStrokeWidth)
        s.heading_color = srgb(headingColor)
        s.heading_length = Float(headingLength)
        s.heading_spread = Float(headingSpread)
        return s
    }
}

extension LvlPuckStyle {
    /// Every number in the style, to compare styles.
    var values: [Float] {
        let colors = [dot_color, ring_color, halo_color, accuracy_fill, accuracy_stroke, heading_color]
        let sizes = [dot_radius, ring_width, halo_width, accuracy_stroke_width, heading_length, heading_spread]
        return colors.flatMap { [$0.0, $0.1, $0.2, $0.3] } + sizes
    }
}

/// A puck icon as the engine has it: what it was made from (nil for a named icon), or its name.
struct PuckIconState: Equatable {
    var key: MarkerIconKey?
    var name: String?
}

/// A puck style as the engine has it, to skip updates that change nothing.
struct PuckStyleState: Equatable {
    var values: [Float]
    var dot: PuckIconState?
    var heading: PuckIconState?
}

/// The user's location on a `LevelMap`: Level's puck, drawn by the engine in the map's own frames, above every label
/// and below the markers. Labels keep clear of its dot. A map shows one puck; a nil location hides it.
///
/// A new location glides there from where the puck is shown, over half a second, carrying its motion on when fixes
/// come faster than that and turning the heading the short way round; without `animated` it jumps. The accuracy
/// circle lies flat on the map and the heading points along the ground when the map is tilted; the dot always faces
/// the screen. `style` sets every colour and size, and can put the app's own icons in place of the dot and the cone.
///
/// Level doesn't ask for the location: the app gets it (with the permission it needs) and passes it here.
public struct LevelLocationPuck {
    public var location: LevelLocation?
    public var style: LevelPuckStyle
    public var animated: Bool

    public init(_ location: LevelLocation?, style: LevelPuckStyle = LevelPuckStyle(), animated: Bool = true) {
        self.location = location
        self.style = style
        self.animated = animated
    }
}

extension LevelMapView {
    /// Where the location puck is; nil hides it. Setting it glides the puck there (see `setLocation(_:animated:)`).
    public var location: LevelLocation? {
        get { puckLocation }
        set { setLocation(newValue, animated: true) }
    }

    /// Shows the location puck at `location`, or hides it (nil). The engine draws it in the map's own frames, above
    /// every label and below the markers, and labels keep clear of its dot. When `animated`, it glides there from where
    /// it's shown over half a second, carrying its motion on when fixes come faster than that and turning the heading
    /// the short way round; the first location shows at once. `puckStyle` sets how it looks.
    ///
    /// Level doesn't ask for the location: the app gets it (with the permission it needs) and passes it here.
    public func setLocation(_ location: LevelLocation?, animated: Bool) {
        puckLocation = location
        if let location {
            let c = location.coordinate
            var native = LvlLocation(lng: c.longitude, lat: c.latitude, accuracy: location.accuracy ?? .nan,
                                     heading: location.heading ?? .nan, animated: animated)
            lvl_map_set_location(handle.pointer, &native)
        } else {
            lvl_map_set_location(handle.pointer, nil)
        }
        follower.wake()
    }

    /// Tells the engine how the puck looks (`puckStyle`), unless nothing changed.
    func applyPuckStyle() {
        let style = puckStyle
        var native = style.native
        let scale = displayScale
        let identity = { (icon: LevelMarkerIcon?) -> PuckIconState? in
            guard let icon else { return nil }
            let key = MarkerIconKey(icon, scale: scale)
            return PuckIconState(key: key, name: key == nil ? icon.name : nil)
        }
        let state = PuckStyleState(values: native.values, dot: identity(style.dotIcon),
                                   heading: identity(style.headingIcon))
        guard state != puckState else { return }
        puckState = state
        // The new icons first, so an icon both use isn't dropped and made again.
        let dot: (String?, MarkerIconKey?)? = style.dotIcon.map { engine.acquireIcon($0, scale: scale) }
        let heading: (String?, MarkerIconKey?)? = style.headingIcon.map { engine.acquireIcon($0, scale: scale) }
        for key in puckIcons { engine.releaseIcon(key) }
        puckIcons = [dot?.1, heading?.1].compactMap { $0 }
        // An icon that couldn't be made is a name nothing is registered under: nothing is drawn there.
        let dotName: String? = dot.map { $0.0 ?? "" }
        let headingName: String? = heading.map { $0.0 ?? "" }
        withOptionalCString(dotName) { dotPointer in
            withOptionalCString(headingName) { headingPointer in
                native.dot_icon = dotPointer
                native.heading_icon = headingPointer
                lvl_map_set_puck_style(handle.pointer, &native)
            }
        }
        follower.wake()
    }

    /// Shows `puck` (a `LevelMap`'s), or hides the puck a `LevelMap` showed.
    func showPuck(_ puck: LevelLocationPuck?) {
        guard let puck else {
            guard showsPuck else { return }
            showsPuck = false
            setLocation(nil, animated: false)
            puckStyle = LevelPuckStyle()
            return
        }
        showsPuck = true
        // Applied only if something changed.
        puckStyle = puck.style
        if puck.location != location { setLocation(puck.location, animated: puck.animated) }
    }
}

/// Runs `body` with `string` as a C string, or with nil.
func withOptionalCString<Result>(_ string: String?, _ body: (UnsafePointer<CChar>?) -> Result) -> Result {
    guard let string else { return body(nil) }
    return string.withCString { body($0) }
}
