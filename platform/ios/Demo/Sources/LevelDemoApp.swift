import CoreLocation
import Level
import SwiftUI

@main
struct LevelDemoApp: App {
    init() {
        // Start the engine at launch so the GPU is warm by the time the map appears.
        _ = LevelEngine.shared
    }

    var body: some Scene {
        WindowGroup {
            DemoView()
        }
    }
}

private let portland = LevelCamera(center: CLLocationCoordinate2D(latitude: 45.5231, longitude: -122.6765), zoom: 13)
private let seattle = LevelCamera(center: CLLocationCoordinate2D(latitude: 47.6062, longitude: -122.3321), zoom: 12)

/// A pin, drawn by the engine from path data: coloured by the app, not by Level.
private let pin = LevelVectorIcon(
    size: CGSize(width: 28, height: 36),
    viewBox: CGRect(x: 0, y: 0, width: 28, height: 36),
    paths: [
        LevelVectorPath("M14 35C14 35 2 21 2 13.5A12 12 0 0 1 26 13.5C26 21 14 35 14 35Z",
                        fill: UIColor(red: 0.894, green: 0.341, blue: 0.180, alpha: 1), stroke: .white,
                        strokeWidth: 2),
        LevelVectorPath("M14 9A4.5 4.5 0 1 1 14 18A4.5 4.5 0 1 1 14 9Z", fill: .white),
    ]
)

private let pinTip = LevelMarkerPlacement(anchor: CGPoint(x: 0.5, y: 1))

/// Light rail stops downtown, as GeoJSON.
private let stops = #"""
{ "type": "FeatureCollection", "features": [
  { "type": "Feature", "properties": { "name": "Pioneer Square" }, "geometry": { "type": "Point", "coordinates": [-122.6790, 45.5189] } },
  { "type": "Feature", "properties": { "name": "Galleria" }, "geometry": { "type": "Point", "coordinates": [-122.6812, 45.5220] } },
  { "type": "Feature", "properties": { "name": "Old Town" }, "geometry": { "type": "Point", "coordinates": [-122.6734, 45.5245] } },
  { "type": "Feature", "properties": { "name": "Rose Quarter" }, "geometry": { "type": "Point", "coordinates": [-122.6668, 45.5306] } },
  { "type": "Feature", "properties": { "name": "Convention Center" }, "geometry": { "type": "Point", "coordinates": [-122.6628, 45.5287] } }
] }
"""#

/// The stops as dots.
private let stopsLayer = #"""
{ "id": "stops", "type": "circle", "source": "stops",
  "radius": 7, "color": "#e8590c", "stroke_width": 2, "stroke_color": "#ffffff" }
"""#

/// Launched with `-probe`: an engine dot and a view ring at one point while the map pans by itself, to measure that
/// view markers move exactly with the map (CI records it).
private let probe = ProcessInfo.processInfo.arguments.contains("-probe")
private let probePoint = CLLocationCoordinate2D(latitude: 45.5205, longitude: -122.6630)
private let probeDot = LevelVectorIcon(
    size: CGSize(width: 12, height: 12),
    viewBox: CGRect(x: 0, y: 0, width: 12, height: 12),
    paths: [LevelVectorPath("M6 0A6 6 0 1 1 6 12A6 6 0 1 1 6 0Z", fill: UIColor(red: 0, green: 1, blue: 0, alpha: 1))]
)

/// Portland in Level Light, or Level Dark when the system is dark, with markers of each kind.
struct DemoView: View {
    @Environment(\.colorScheme) private var colorScheme
    @State private var map = LevelMapController(camera: portland)
    @State private var dropped: [DroppedPin] = []
    @State private var selected: String?
    @State private var here = simulatedLocation(step: 0)
    @State private var showsStops = false
    @State private var blueWater = false
    @State private var buildings = true

    var body: some View {
        ZStack(alignment: .bottomLeading) {
            LevelMap(controller: map, theme: colorScheme == .dark ? "dark" : nil,
                     // A tap on a place's name selects it (Level Light's place names are interactive).
                     onTap: { tap in selected = tap.features.first?.properties["name"]?.stringValue },
                     onLongPress: { tap in
                         if let coordinate = tap.coordinate { dropped.append(DroppedPin(coordinate: coordinate)) }
                     }) {
                // The user's location, simulated: it glides from fix to fix.
                if !probe {
                    LevelLocationPuck(here)
                }
                // A SwiftUI view as an icon: the engine draws it (again when `key` changes), labels keep clear of it.
                LevelMarker(CLLocationCoordinate2D(latitude: 45.5231, longitude: -122.6813),
                            icon: .view(key: selected == "Powell's") { PriceTag(text: "Powell's", selected: selected == "Powell's") },
                            placement: LevelMarkerPlacement(anchor: CGPoint(x: 0.5, y: 1), zIndex: 1),
                            onTap: { selected = "Powell's" })
                // A live view: it pulses and counts its own taps, and moves exactly with the map.
                LevelMarkerView(CLLocationCoordinate2D(latitude: 45.5260, longitude: -122.6600)) {
                    LiveBadge { taps in selected = "Live view · tapped \(taps)×" }
                }
                // Crowded markers that give way to one another by priority as the map zooms out.
                for (index, bridge) in bridges.enumerated() {
                    LevelMarker(bridge.coordinate, icon: .vector(pin),
                                placement: LevelMarkerPlacement(anchor: CGPoint(x: 0.5, y: 1),
                                                                collisionPriority: Double(bridges.count - index)),
                                onTap: { selected = "\(bridge.name) Bridge" })
                        .id(bridge.name)
                }
                for point in dropped {
                    LevelMarker(point.coordinate, icon: .vector(pin), placement: pinTip,
                                onTap: { dropped.removeAll { $0.id == point.id } })
                        .id(point.id)
                }
                // GeoJSON drawn by the style, below the labels.
                if showsStops {
                    LevelGeoJSONSource("stops", json: stops)
                    LevelStyleLayer(stopsLayer, below: "street-names")
                }
                if probe {
                    LevelMarker(probePoint, icon: .vector(probeDot),
                                placement: LevelMarkerPlacement(zIndex: 10, blocksLabels: false))
                    LevelMarkerView(probePoint, placement: LevelMarkerPlacement(blocksLabels: false)) {
                        Circle().strokeBorder(Color(red: 0, green: 0, blue: 1), lineWidth: 4).frame(width: 44, height: 44)
                    }
                }
            }
            .ignoresSafeArea()
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Button("Seattle") { map.fly(to: seattle) }
                    Button("Portland") { map.fly(to: portland) }
                    Button("Fit pins") { map.fit(dropped.map(\.coordinate), padding: UIEdgeInsets(top: 48, left: 48, bottom: 48, right: 48)) }
                }
                .buttonStyle(.bordered)
                // The style, edited at runtime: a paint colour fades, a hidden layer just stops drawing.
                HStack(spacing: 8) {
                    Button(blueWater ? "Grey water" : "Blue water") {
                        blueWater.toggle()
                        try? map.setLayerProperty("color", of: "water", to: blueWater ? "#6fa8dc" : "@water")
                    }
                    Button(buildings ? "Hide buildings" : "Show buildings") {
                        buildings.toggle()
                        try? map.setLayerProperty("visible", of: "building", to: .bool(buildings))
                    }
                    Button(showsStops ? "Hide stops" : "Stops") { showsStops.toggle() }
                }
                .buttonStyle(.bordered)
                Text("Level \(Level.version) · \(selected ?? "tap a place, long-press to drop a pin")")
                    .font(.caption)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8))
            }
            .padding(12)
        }
        .task {
            // The simulated ride: a fix a second.
            var step = 0
            while !probe && !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                step += 1
                here = simulatedLocation(step: step)
            }
        }
        .task {
            guard probe else { return }
            // Pans back and forth by itself.
            try? await Task.sleep(for: .seconds(3))
            for i in 0..<20 {
                var camera = portland
                if i % 2 == 0 { camera.center.longitude += 0.012 }
                map.ease(to: camera, duration: 1.2)
                try? await Task.sleep(for: .seconds(1.5))
            }
        }
    }
}

/// A ride round downtown Portland, one fix a second, standing in for the device's location so the demo needs no
/// permission: a circle of 150 m, clockwise, heading along it, the accuracy wandering between 5 and 25 m.
private func simulatedLocation(step: Int) -> LevelLocation {
    let angle = Double(step) * 3
    let radians = angle * .pi / 180
    let metresPerDegree = 111_320.0
    let centre = portland.center
    let latitude = centre.latitude + 150 * cos(radians) / metresPerDegree
    let longitude = centre.longitude + 150 * sin(radians) / (metresPerDegree * cos(centre.latitude * .pi / 180))
    return LevelLocation(CLLocationCoordinate2D(latitude: latitude, longitude: longitude),
                         accuracy: 15 + 10 * sin(Double(step) / 5), heading: angle + 90)
}

private struct DroppedPin: Identifiable {
    let id = UUID()
    let coordinate: CLLocationCoordinate2D
}

private let bridges: [(name: String, coordinate: CLLocationCoordinate2D)] = [
    ("Steel", CLLocationCoordinate2D(latitude: 45.5275, longitude: -122.6690)),
    ("Burnside", CLLocationCoordinate2D(latitude: 45.5230, longitude: -122.6680)),
    ("Morrison", CLLocationCoordinate2D(latitude: 45.5170, longitude: -122.6700)),
    ("Hawthorne", CLLocationCoordinate2D(latitude: 45.5130, longitude: -122.6710)),
]

/// Pulses, and counts its own taps.
private struct LiveBadge: View {
    let onTap: (Int) -> Void
    @State private var taps = 0
    @State private var pulsing = false

    var body: some View {
        Text("\(taps)")
            .font(.headline)
            .foregroundStyle(.white)
            .frame(width: 44, height: 44)
            .background(Circle().fill(Color(red: 0.180, green: 0.525, blue: 0.671)))
            .scaleEffect(pulsing ? 1.15 : 0.85)
            .frame(width: 52, height: 52)
            .contentShape(Circle())
            .onTapGesture {
                taps += 1
                onTap(taps)
            }
            .onAppear {
                withAnimation(.easeInOut(duration: 0.9).repeatForever()) { pulsing = true }
            }
    }
}

private struct PriceTag: View {
    let text: String
    let selected: Bool

    var body: some View {
        Text(text)
            .font(.subheadline.weight(.medium))
            .foregroundStyle(selected ? .white : Color(red: 0.106, green: 0.106, blue: 0.122))
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(RoundedRectangle(cornerRadius: 8).fill(selected ? Color(red: 0.106, green: 0.106, blue: 0.122) : .white))
    }
}
