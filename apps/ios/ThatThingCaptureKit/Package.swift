// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "ThatThingCaptureKit",
    platforms: [
        .iOS(.v17),
        .macOS(.v14),
    ],
    products: [
        .library(name: "ThatThingCaptureKit", targets: ["ThatThingCaptureKit"])
    ],
    targets: [
        .target(name: "ThatThingCaptureKit"),
        .testTarget(name: "ThatThingCaptureKitTests", dependencies: ["ThatThingCaptureKit"]),
    ]
)
