import AppKit
import Sparkle

/// Sparkle's standard updater, shared by the app menu, the menu bar menu and Settings.
///
/// Only a bundled app whose Info.plist names an `SUFeedURL` starts it, so `swift run`, the
/// snapshot renderer and tests never check for updates. Set `THATTHING_UPDATE_FEED_URL` to point a
/// build at another appcast for local testing. Sparkle still checks the feed and every update
/// against `SUPublicEDKey` in Info.plist, so the override cannot change who may sign an update.
@MainActor
final class AppUpdater: NSObject, ObservableObject, NSMenuItemValidation {
    static let shared = AppUpdater()
    nonisolated static let feedOverrideKey = "THATTHING_UPDATE_FEED_URL"

    @Published private(set) var canCheckForUpdates = false
    private var controller: SPUStandardUpdaterController?
    private var canCheckObservation: NSKeyValueObservation?
    private let events = UpdaterEvents()

    var isAvailable: Bool { controller != nil }

    var automaticallyChecks: Bool {
        get { controller?.updater.automaticallyChecksForUpdates ?? false }
        set {
            objectWillChange.send()
            controller?.updater.automaticallyChecksForUpdates = newValue
        }
    }

    var automaticallyDownloads: Bool {
        get { controller?.updater.automaticallyDownloadsUpdates ?? false }
        set {
            objectWillChange.send()
            controller?.updater.automaticallyDownloadsUpdates = newValue
        }
    }

    var lastCheck: Date? { controller?.updater.lastUpdateCheckDate }

    nonisolated static func isUpdatable(_ bundle: Bundle) -> Bool {
        guard bundle.bundleURL.pathExtension == "app",
            let feed = bundle.object(forInfoDictionaryKey: "SUFeedURL") as? String
        else { return false }
        return !feed.isEmpty
    }

    nonisolated static func feedOverride(_ environment: [String: String]) -> String? {
        guard let raw = environment[feedOverrideKey]?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty
        else { return nil }
        return raw
    }

    func start() {
        guard controller == nil else { return }
        guard Self.isUpdatable(.main) else {
            Diagnostics.log("updater_disabled", fields: ["reason": "not a bundled app with SUFeedURL"])
            return
        }
        let controller = SPUStandardUpdaterController(startingUpdater: false, updaterDelegate: events, userDriverDelegate: events)
        canCheckObservation = controller.updater.observe(\.canCheckForUpdates, options: [.initial, .new]) { [weak self] updater, _ in
            let canCheck = updater.canCheckForUpdates
            MainActor.assumeIsolated { self?.canCheckForUpdates = canCheck }
        }
        do {
            try controller.updater.start()
        } catch {
            let ns = error as NSError
            Diagnostics.log(
                "updater_start_failed", level: "error",
                fields: ["error_kind": "\(ns.domain):\(ns.code)", "message": ns.localizedDescription])
        }
        self.controller = controller
        Diagnostics.log(
            "updater_started",
            fields: [
                "feed": Self.feedOverride(ProcessInfo.processInfo.environment) ?? "default",
                "automatic_checks": controller.updater.automaticallyChecksForUpdates ? "1" : "0",
            ])
    }

    @objc func checkForUpdates(_ sender: Any?) {
        controller?.checkForUpdates(sender)
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        menuItem.action == #selector(checkForUpdates(_:)) ? canCheckForUpdates : true
    }
}

/// Logs each step of an update to `app.jsonl` and supplies the feed override.
private final class UpdaterEvents: NSObject, SPUUpdaterDelegate, SPUStandardUserDriverDelegate {
    func feedURLString(for updater: SPUUpdater) -> String? {
        AppUpdater.feedOverride(ProcessInfo.processInfo.environment)
    }

    func updater(_ updater: SPUUpdater, didFindValidUpdate item: SUAppcastItem) {
        Diagnostics.log("update_found", fields: ["version": item.displayVersionString, "build": item.versionString])
    }

    func updaterDidNotFindUpdate(_ updater: SPUUpdater) {
        Diagnostics.log("update_none")
    }

    func updater(_ updater: SPUUpdater, didDownloadUpdate item: SUAppcastItem) {
        Diagnostics.log("update_downloaded", fields: ["version": item.displayVersionString])
    }

    func updater(_ updater: SPUUpdater, failedToDownloadUpdate item: SUAppcastItem, error: Error) {
        Self.logError("update_download_failed", error)
    }

    func updater(_ updater: SPUUpdater, willInstallUpdate item: SUAppcastItem) {
        Diagnostics.log("update_installing", fields: ["version": item.displayVersionString])
    }

    func updaterWillRelaunchApplication(_ updater: SPUUpdater) {
        Diagnostics.log("update_relaunching")
    }

    func updater(_ updater: SPUUpdater, didAbortWithError error: Error) {
        let ns = error as NSError
        // Sparkle ends every check that finds nothing with SUNoUpdateError; updaterDidNotFindUpdate logs it.
        if ns.domain == SUSparkleErrorDomain, ns.code == Int(SUError.noUpdateError.rawValue) { return }
        Self.logError("update_aborted", error)
    }

    /// That Thing often runs as a menu bar app with no Dock icon, so scheduled update alerts
    /// should not jump in front of whatever the user is doing.
    var supportsGentleScheduledUpdateReminders: Bool { true }

    private static func logError(_ event: String, _ error: Error) {
        let ns = error as NSError
        var fields = ["error_kind": "\(ns.domain):\(ns.code)", "message": ns.localizedDescription]
        if let underlying = ns.userInfo[NSUnderlyingErrorKey] as? NSError {
            fields["underlying"] = "\(underlying.domain):\(underlying.code) \(underlying.localizedDescription)"
        }
        Diagnostics.log(event, level: "error", fields: fields)
    }
}
