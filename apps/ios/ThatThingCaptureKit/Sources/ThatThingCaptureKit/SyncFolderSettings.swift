import Foundation

/// The user's opt-in to deliver captures into a folder they picked in Files. Stored in the App Group defaults.
public struct SyncFolderSettings {
    public enum SettingsError: Error, LocalizedError {
        case accessDenied
        case notConfigured

        public var errorDescription: String? {
            switch self {
            case .accessDenied: "That Thing lost access to the sync folder. Choose it again in Settings."
            case .notConfigured: "Mac sync is off."
            }
        }
    }

    private enum Key {
        static let bookmark = "syncFolder.bookmark"
        static let name = "syncFolder.name"
        static let lastSync = "syncFolder.lastSync"
        static let lastError = "syncFolder.lastError"
    }

    private let defaults: UserDefaults

    public init(defaults: UserDefaults = AppGroup.defaults) {
        self.defaults = defaults
    }

    public var isEnabled: Bool { defaults.data(forKey: Key.bookmark) != nil }
    public var folderName: String? { defaults.string(forKey: Key.name) }
    public var lastSync: Date? { defaults.object(forKey: Key.lastSync) as? Date }
    public var lastError: String? { defaults.string(forKey: Key.lastError) }

    /// Saves a bookmark to a folder the user just picked. `url` must come from the document picker.
    public func enable(folder url: URL) throws {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let bookmark = try url.bookmarkData(options: [], includingResourceValuesForKeys: nil, relativeTo: nil)
        defaults.set(bookmark, forKey: Key.bookmark)
        defaults.set(url.lastPathComponent, forKey: Key.name)
        defaults.removeObject(forKey: Key.lastError)
    }

    public func disable() {
        for key in [Key.bookmark, Key.name, Key.lastSync, Key.lastError] {
            defaults.removeObject(forKey: key)
        }
    }

    /// Opens the folder for the duration of `body`, refreshing a stale bookmark when needed.
    public func withFolder<T>(_ body: (URL) throws -> T) throws -> T {
        guard let bookmark = defaults.data(forKey: Key.bookmark) else { throw SettingsError.notConfigured }
        var stale = false
        let url = try URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale)
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard scoped || FileManager.default.fileExists(atPath: url.path) else { throw SettingsError.accessDenied }
        if stale, let fresh = try? url.bookmarkData(options: [], includingResourceValuesForKeys: nil, relativeTo: nil) {
            defaults.set(fresh, forKey: Key.bookmark)
        }
        return try body(url)
    }

    /// Flushes the queue into the chosen folder and records the outcome for the settings screen.
    @discardableResult
    public func sync(_ queue: CaptureQueue) -> SyncReport {
        guard isEnabled else { return SyncReport() }
        let report: SyncReport
        do {
            report = try withFolder { CaptureSync.flush(queue, to: FolderExporter(destination: $0)) }
        } catch {
            defaults.set(error.localizedDescription, forKey: Key.lastError)
            return SyncReport(failures: ["folder": error.localizedDescription])
        }
        if let error = report.firstError {
            defaults.set(error, forKey: Key.lastError)
        } else {
            defaults.removeObject(forKey: Key.lastError)
            defaults.set(Date(), forKey: Key.lastSync)
        }
        return report
    }
}
