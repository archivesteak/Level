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

    var body: some View {
        ZStack(alignment: .bottomLeading) {
            LevelMap(controller: map, theme: colorScheme == .dark ? "dark" : nil,
                     onTap: { _ in selected = nil },
                     onLongPress: { tap in
                         if let coordinate = tap.coordinate { dropped.append(DroppedPin(coordinate: coordinate)) }
                     }) {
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
                Text("Level \(Level.version) · \(selected ?? "long-press to drop a pin")")
                    .font(.caption)
            }
            .padding(12)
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
