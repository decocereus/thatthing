import Foundation

/// Local-only rolling diagnostics under `~/Library/Logs/Engram/` (or `ENGRAM_LOG_DIR` in tests).
/// Captures daemon stderr and structured app error events so dogfooding issues can be debugged
/// without ever recording capture contents, passphrases, or tokens.
enum Diagnostics {
    static let maxLogBytes: UInt64 = 2 * 1024 * 1024
    private static let queue = DispatchQueue(label: "ai.engram.diagnostics", qos: .utility)

    static var logDirectory: URL {
        if let override = ProcessInfo.processInfo.environment["ENGRAM_LOG_DIR"]?
            .trimmingCharacters(in: .whitespacesAndNewlines),
           !override.isEmpty
        {
            return URL(fileURLWithPath: override, isDirectory: true)
        }
        return FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Logs/Engram", isDirectory: true)
    }

    static var daemonLogURL: URL { logDirectory.appendingPathComponent("daemon.log") }
    static var appLogURL: URL { logDirectory.appendingPathComponent("app.jsonl") }

    /// Streams a managed daemon's stdout/stderr through a `Pipe` into `daemon.log`, rotating
    /// mid-stream whenever `daemon.log` would exceed `limit`.
    final class DaemonLogSink: @unchecked Sendable {
        let pipe = Pipe()

        init(directory: URL? = nil, limit: UInt64 = Diagnostics.maxLogBytes) {
            let dir = directory ?? Diagnostics.logDirectory
            let url = dir.appendingPathComponent("daemon.log")
            try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            pipe.fileHandleForReading.readabilityHandler = { handle in
                let data = handle.availableData
                if data.isEmpty {
                    handle.readabilityHandler = nil
                    return
                }
                Diagnostics.appendBytes(data, to: url, dir: dir, limit: limit)
            }
        }

        /// Close the parent's copy of the write end right after `Process.run()` so EOF arrives
        /// automatically when the child exits.
        func closeParentWriteHandle() {
            try? pipe.fileHandleForWriting.close()
        }

        func close() {
            pipe.fileHandleForReading.readabilityHandler = nil
            try? pipe.fileHandleForWriting.close()
            try? pipe.fileHandleForReading.close()
        }

        deinit {
            close()
        }
    }

    static func makeDaemonLogSink(in directory: URL? = nil, limit: UInt64 = maxLogBytes) -> DaemonLogSink {
        DaemonLogSink(directory: directory, limit: limit)
    }

    /// Appends one structured JSONL event to `app.jsonl`. Safe from any thread; never blocks UI.
    static func log(_ event: String, level: String = "info", fields: [String: String] = [:], in directory: URL? = nil) {
        let dir = directory ?? logDirectory
        let ts = ISO8601DateFormatter().string(from: Date())
        var payload: [String: String] = [
            "ts": ts,
            "level": level,
            "event": event,
        ]
        for (k, v) in fields {
            payload[k] = String(v.prefix(300))
        }
        queue.async {
            writeJSONLine(payload, to: dir.appendingPathComponent("app.jsonl"), dir: dir)
        }
    }

    /// Synchronous helper for deterministic unit tests.
    static func flushForTests() {
        queue.sync {}
    }

    private static func appendBytes(_ data: Data, to url: URL, dir: URL, limit: UInt64) {
        queue.sync {
            writeBytesUnlocked(data, to: url, dir: dir, limit: limit)
        }
    }

    private static func writeJSONLine(_ payload: [String: String], to url: URL, dir: URL) {
        do {
            var data = try JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
            data.append(0x0A)
            writeBytesUnlocked(data, to: url, dir: dir, limit: maxLogBytes)
        } catch {}
    }

    private static func writeBytesUnlocked(_ data: Data, to url: URL, dir: URL, limit: UInt64) {
        do {
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            rotateIfOversized(url, limit: limit, incomingBytes: UInt64(data.count))
            if !FileManager.default.fileExists(atPath: url.path) {
                FileManager.default.createFile(atPath: url.path, contents: nil, attributes: [.posixPermissions: 0o600])
            }
            let handle = try FileHandle(forWritingTo: url)
            defer { try? handle.close() }
            try handle.seekToEnd()
            try handle.write(contentsOf: data)
        } catch {}
    }

    static func rotateIfOversized(_ url: URL, limit: UInt64 = maxLogBytes, incomingBytes: UInt64 = 0) {
        let fm = FileManager.default
        guard let attrs = try? fm.attributesOfItem(atPath: url.path),
              let size = attrs[.size] as? UInt64,
              size >= limit || (size > 0 && incomingBytes > 0 && size + incomingBytes > limit)
        else { return }
        let backup = url.appendingPathExtension("1")
        try? fm.removeItem(at: backup)
        try? fm.moveItem(at: url, to: backup)
    }
}

/// Checks standard macOS app bundle locations for T3 Code (stable or Nightly) without probing
/// any undocumented local ports.
enum T3CodeApp {
    static var isInstalledOnMac: Bool {
        let fm = FileManager.default
        let homeApps = fm.homeDirectoryForCurrentUser.appendingPathComponent("Applications", isDirectory: true)
        let dirs = [URL(fileURLWithPath: "/Applications", isDirectory: true), homeApps]
        let names = ["T3 Code.app", "T3 Code (Nightly).app"]
        return dirs.contains { dir in
            names.contains { fm.fileExists(atPath: dir.appendingPathComponent($0).path) }
        }
    }
}
