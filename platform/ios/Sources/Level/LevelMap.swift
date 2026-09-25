import SwiftUI

/// A Level map in SwiftUI. It starts at `camera`; after that, the user moves it (read it back with a
/// `LevelMapView` through `UIViewRepresentable` when needed).
///
/// `theme` picks one of the style's themes (nil: its base palette), for example
/// `colorScheme == .dark ? "dark" : nil`; changing it cross-fades every colour. A style with errors isn't shown:
/// `onStyleError` gets every problem found (they're logged when it's nil).
public struct LevelMap: UIViewRepresentable {
    private let camera: LevelCamera
    private let style: LevelStyle
    private let theme: String?
    private let background: Color?
    private let onStyleError: ((String) -> Void)?

    public init(camera: LevelCamera = .world, style: LevelStyle = .light, theme: String? = nil,
                background: Color? = nil, onStyleError: ((String) -> Void)? = nil) {
        self.camera = camera
        self.style = style
        self.theme = theme
        self.background = background
        self.onStyleError = onStyleError
    }

    public func makeUIView(context: Context) -> LevelMapView {
        let view = LevelMapView(camera: camera, style: style, theme: theme)
        view.onStyleError = onStyleError
        view.mapBackgroundColor = background.map { UIColor($0) }
        return view
    }

    public func updateUIView(_ view: LevelMapView, context: Context) {
        view.onStyleError = onStyleError
        if view.style != style { view.style = style }
        view.setTheme(theme, animated: !context.transaction.disablesAnimations)
        view.mapBackgroundColor = background.map { UIColor($0) }
    }
}
