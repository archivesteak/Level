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

/// Portland in Level Light, or Level Dark when the system is dark.
struct DemoView: View {
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        ZStack(alignment: .bottomLeading) {
            LevelMap(camera: LevelCamera(center: CLLocationCoordinate2D(latitude: 45.5231, longitude: -122.6765),
                                         zoom: 13),
                     theme: colorScheme == .dark ? "dark" : nil)
                .ignoresSafeArea()
            Text("Level \(Level.version)")
                .font(.caption)
                .padding(12)
        }
    }
}
