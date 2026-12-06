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
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ]
        )
    ]
)
