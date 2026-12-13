// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "EngramMac",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "EngramMac", targets: ["EngramMac"])
    ],
    dependencies: [.package(path: "../ios/EngramCaptureKit")],
    targets: [
        .executableTarget(
            name: "EngramMac",
            dependencies: ["EngramCaptureKit"],
            path: "Sources/EngramMac",
            resources: [.copy("Resources/Fonts"), .copy("Resources/Artwork")],
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ]
        ),
        .testTarget(
            name: "EngramMacTests",
            dependencies: ["EngramMac"],
            path: "Tests/EngramMacTests",
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ]
        ),
    ]
)
