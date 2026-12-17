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
    dependencies: [
        .package(path: "../ios/EngramCaptureKit"),
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.11.0"),
    ],
    targets: [
        .executableTarget(
            name: "EngramMac",
            dependencies: ["EngramCaptureKit", .product(name: "Sparkle", package: "Sparkle")],
            path: "Sources/EngramMac",
            resources: [.copy("Resources/Fonts"), .copy("Resources/Artwork")],
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ],
            linkerSettings: [
                // The app bundle embeds Sparkle.framework in Contents/Frameworks.
                .unsafeFlags(["-Xlinker", "-rpath", "-Xlinker", "@executable_path/../Frameworks"])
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
