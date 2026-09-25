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
            ZStack(alignment: .bottomLeading) {
                LevelMap(camera: LevelCamera(center: CLLocationCoordinate2D(latitude: 45.5231, longitude: -122.6765),
                                             zoom: 13))
                    .ignoresSafeArea()
                Text("Level \(Level.version)")
                    .font(.caption)
                    .padding(12)
            }
        }
    }
}
