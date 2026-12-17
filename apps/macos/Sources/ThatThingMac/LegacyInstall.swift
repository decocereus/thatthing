import Foundation

/// Names from before the app was renamed That Thing (it was called Engram), and the one-time
/// import of its preferences. This is the only Swift file that knows the old names. The vault
/// folder, agent configs and the sync token move in the Rust core (`crates/core/src/legacy.rs`),
/// which the daemon runs before it opens the vault.
enum LegacyInstall {
    /// The bundle identifier, and so the preferences domain, of builds before the rename.
    static let defaultsDomain = "ai.engram.macos"
    /// Where builds before the rename wrote their logs, relative to the home folder. Left in
    /// place: the app neither reads nor writes it.
    static let logDirectory = "Library/Logs/Engram"
    /// Set once the old preferences were looked at, so the import never runs twice.
    static let importedKey = "legacyPreferencesImported"
    /// Names a stand-in for the old domain, so a test build never reads the real one.
    static let domainOverrideKey = "THATTHING_DEV_LEGACY_DEFAULTS_DOMAIN"

    /// Copies every preference the old app saved (onboarding, shortcuts, update and capture
    /// settings, window frames) that this app has not set yet, once. Returns how many keys it
    /// copied. Values this app already has always win.
    @discardableResult
    static func importPreferences(
        into defaults: UserDefaults = .standard,
        ownDomain: String? = Bundle.main.bundleIdentifier,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> Int {
        guard !defaults.bool(forKey: importedKey) else { return 0 }
        let source = environment[domainOverrideKey].flatMap { $0.isEmpty ? nil : $0 } ?? defaultsDomain
        let old = defaults.persistentDomain(forName: source) ?? [:]
        let own = ownDomain.flatMap { defaults.persistentDomain(forName: $0) }
        var copied = 0
        for (key, value) in old where key != importedKey {
            let alreadySet = own.map { $0[key] != nil } ?? (defaults.object(forKey: key) != nil)
            guard !alreadySet else { continue }
            defaults.set(value, forKey: key)
            copied += 1
        }
        defaults.set(true, forKey: importedKey)
        Diagnostics.log("legacy_preferences_imported", fields: ["keys": "\(copied)", "found": old.isEmpty ? "0" : "1"])
        return copied
    }
}
