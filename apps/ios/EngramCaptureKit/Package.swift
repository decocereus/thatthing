// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "EngramCaptureKit",
    platforms: [
        .iOS(.v17),
        .macOS(.v14),
    ],
    products: [
        .library(name: "EngramCaptureKit", targets: ["EngramCaptureKit"])
    ],
    targets: [
        .target(name: "EngramCaptureKit"),
        .testTarget(name: "EngramCaptureKitTests", dependencies: ["EngramCaptureKit"]),
    ]
)
