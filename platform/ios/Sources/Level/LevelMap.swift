import SwiftUI

/// A Level map in SwiftUI. It starts at `camera`; after that, the user moves it (read it back with a
/// `LevelMapView` through `UIViewRepresentable` when needed).
public struct LevelMap: UIViewRepresentable {
    private let camera: LevelCamera
    private let style: LevelStyle
    private let background: Color?

    public init(camera: LevelCamera = .world, style: LevelStyle = .light, background: Color? = nil) {
        self.camera = camera
        self.style = style
        self.background = background
    }

    public func makeUIView(context: Context) -> LevelMapView {
        let view = LevelMapView(camera: camera, style: style)
        view.mapBackgroundColor = background.map { UIColor($0) }
        return view
    }

    public func updateUIView(_ view: LevelMapView, context: Context) {
        if view.style != style { view.style = style }
        view.mapBackgroundColor = background.map { UIColor($0) }
    }
}
