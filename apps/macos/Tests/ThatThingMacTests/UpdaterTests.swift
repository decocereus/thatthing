import XCTest

@testable import ThatThingMac

final class UpdaterTests: XCTestCase {
    func testFeedOverrideIgnoresBlankValues() {
        XCTAssertNil(AppUpdater.feedOverride([:]))
        XCTAssertNil(AppUpdater.feedOverride([AppUpdater.feedOverrideKey: "  \n"]))
        XCTAssertEqual(
            AppUpdater.feedOverride([AppUpdater.feedOverrideKey: " http://127.0.0.1:8123/appcast.xml "]),
            "http://127.0.0.1:8123/appcast.xml")
    }

    func testOnlyBundledAppsWithAFeedStartTheUpdater() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("updater-tests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }

        func bundle(_ name: String, feed: String?) throws -> Bundle {
            let contents = root.appendingPathComponent(name).appendingPathComponent("Contents")
            try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
            var info: [String: Any] = ["CFBundleIdentifier": "test.\(UUID().uuidString)"]
            if let feed { info["SUFeedURL"] = feed }
            let data = try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0)
            try data.write(to: contents.appendingPathComponent("Info.plist"))
            return try XCTUnwrap(Bundle(url: root.appendingPathComponent(name)))
        }

        XCTAssertTrue(AppUpdater.isUpdatable(try bundle("Feed.app", feed: "https://thatthing.app/appcast.xml")))
        XCTAssertFalse(AppUpdater.isUpdatable(try bundle("NoFeed.app", feed: nil)))
        XCTAssertFalse(AppUpdater.isUpdatable(try bundle("EmptyFeed.app", feed: "")))
        XCTAssertFalse(AppUpdater.isUpdatable(try bundle("Feed.bundle", feed: "https://thatthing.app/appcast.xml")))
    }
}
