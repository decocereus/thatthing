import XCTest

@testable import ThatThingMac

/// The one-time import of preferences from the app's bundle id before the rename. Every test
/// uses throwaway domains, so neither the real old nor the real new preferences are read.
final class LegacyInstallTests: XCTestCase {
    private var ownName = ""
    private var oldName = ""
    private var defaults: UserDefaults!

    override func setUpWithError() throws {
        ownName = "app.thatthing.tests." + UUID().uuidString
        oldName = "app.thatthing.tests.legacy." + UUID().uuidString
        defaults = try XCTUnwrap(UserDefaults(suiteName: ownName))
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: ownName)
        defaults.removePersistentDomain(forName: oldName)
    }

    private func importOnce() -> Int {
        LegacyInstall.importPreferences(
            into: defaults, ownDomain: ownName, environment: [LegacyInstall.domainOverrideKey: oldName])
    }

    func testCopiesOldPreferencesOnceWithoutOverwriting() {
        defaults.setPersistentDomain(
            ["onboarded": true, "SUEnableAutomaticChecks": false, "keepInDock": true, "attachContext": false],
            forName: oldName)
        defaults.set(false, forKey: "keepInDock")

        XCTAssertEqual(importOnce(), 3)
        XCTAssertTrue(defaults.bool(forKey: "onboarded"))
        XCTAssertEqual(defaults.object(forKey: "SUEnableAutomaticChecks") as? Bool, false)
        XCTAssertEqual(defaults.object(forKey: "attachContext") as? Bool, false)
        XCTAssertFalse(defaults.bool(forKey: "keepInDock"), "a value the new app already has wins")
        XCTAssertTrue(defaults.bool(forKey: LegacyInstall.importedKey))

        defaults.setPersistentDomain(["onboarded": false, "late": 1], forName: oldName)
        XCTAssertEqual(importOnce(), 0, "runs once")
        XCTAssertTrue(defaults.bool(forKey: "onboarded"))
        XCTAssertNil(defaults.object(forKey: "late"))
    }

    func testFreshInstallOnlyRecordsTheCheck() {
        XCTAssertEqual(importOnce(), 0)
        XCTAssertFalse(defaults.bool(forKey: "onboarded"))
        XCTAssertTrue(defaults.bool(forKey: LegacyInstall.importedKey))
    }

    func testShortcutsCarryOver() throws {
        let scratch = "app.thatthing.tests.shortcut." + UUID().uuidString
        let old = try XCTUnwrap(UserDefaults(suiteName: scratch))
        defer { old.removePersistentDomain(forName: scratch) }
        ShortcutAction.recallContext.save(.captureFallback, in: old)
        defaults.setPersistentDomain(old.persistentDomain(forName: scratch) ?? [:], forName: oldName)

        XCTAssertGreaterThan(importOnce(), 0)
        XCTAssertEqual(ShortcutAction.recallContext.saved(in: defaults), .captureFallback)
    }
}
