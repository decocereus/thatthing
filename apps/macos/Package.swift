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
    targets: [
        .executableTarget(
            name: "EngramMac",
            path: "Sources/EngramMac",
            resources: [.copy("Resources/Fonts")],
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
