// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "ThatThingMac",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "ThatThingMac", targets: ["ThatThingMac"])
    ],
    dependencies: [
        .package(path: "../ios/ThatThingCaptureKit"),
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.11.0"),
    ],
    targets: [
        .executableTarget(
            name: "ThatThingMac",
            dependencies: ["ThatThingCaptureKit", .product(name: "Sparkle", package: "Sparkle")],
            path: "Sources/ThatThingMac",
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
            name: "ThatThingMacTests",
            dependencies: ["ThatThingMac"],
            path: "Tests/ThatThingMacTests",
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ]
        ),
    ]
)
