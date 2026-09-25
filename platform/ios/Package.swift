// swift-tools-version: 6.0
// The Level iOS SDK. `LevelCore.xcframework` (the Rust engine) is built by scripts/build-ios.sh on a Mac.
import PackageDescription

let package = Package(
    name: "Level",
    platforms: [.iOS(.v17)],
    products: [
        .library(name: "Level", targets: ["Level"]),
    ],
    targets: [
        .binaryTarget(name: "LevelCore", path: "LevelCore.xcframework"),
        .target(
            name: "Level",
            dependencies: ["LevelCore"],
            linkerSettings: [
                .linkedFramework("Metal"),
                .linkedFramework("QuartzCore"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("CoreLocation"),
                .linkedFramework("Foundation"),
                .linkedFramework("UIKit"),
            ]
        ),
    ]
)
