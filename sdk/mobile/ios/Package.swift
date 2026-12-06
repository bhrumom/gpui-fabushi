// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "FabushiAppHost",
    platforms: [
        .iOS(.v16),
        .macOS(.v13),
    ],
    products: [
        .library(
            name: "FabushiAppHost",
            targets: ["FabushiAppHost"]
        ),
    ],
    targets: [
        .target(
            name: "FabushiAppHost",
            path: "Sources/FabushiAppHost"
        ),
        .testTarget(
            name: "FabushiAppHostTests",
            dependencies: ["FabushiAppHost"],
            path: "Tests/FabushiAppHostTests"
        ),
    ]
)
