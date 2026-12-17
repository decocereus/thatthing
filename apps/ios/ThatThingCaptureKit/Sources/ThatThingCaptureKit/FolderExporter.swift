import Foundation

/// Writes captures into a folder the Mac watches. Each capture lands as one complete `<id>.thatthingcapture` file.
public struct FolderExporter: Sendable {
    public enum Outcome: Equatable, Sendable {
        case written
        case alreadyPresent
    }

    public let destination: URL

    public init(destination: URL) {
        self.destination = destination
    }

    /// Stages the file under a hidden name, then renames it, so a watcher never sees a half-written capture.
    /// A file that already exists with the same id counts as delivered, which makes retries safe.
    public func export(_ envelope: CaptureEnvelope) throws -> Outcome {
        let data = try envelope.encoded()
        let target = destination.appendingPathComponent(envelope.fileName)
        var coordinationError: NSError?
        var result: Result<Outcome, Error> = .failure(CocoaError(.fileWriteUnknown))
        NSFileCoordinator(filePresenter: nil).coordinate(
            writingItemAt: target, options: .forReplacing, error: &coordinationError
        ) { url in
            result = Result { try Self.write(data, to: url) }
        }
        if let coordinationError { throw coordinationError }
        return try result.get()
    }

    private static func write(_ data: Data, to url: URL) throws -> Outcome {
        let manager = FileManager.default
        if manager.fileExists(atPath: url.path) { return .alreadyPresent }
        let staging = url.deletingLastPathComponent().appendingPathComponent(".\(url.lastPathComponent).partial")
        try? manager.removeItem(at: staging)
        try data.write(to: staging)
        do {
            try manager.moveItem(at: staging, to: url)
        } catch {
            try? manager.removeItem(at: staging)
            if manager.fileExists(atPath: url.path) { return .alreadyPresent }
            throw error
        }
        return .written
    }
}

public struct SyncReport: Equatable, Sendable {
    public var delivered: [String] = []
    public var failures: [String: String] = [:]

    public init(delivered: [String] = [], failures: [String: String] = [:]) {
        self.delivered = delivered
        self.failures = failures
    }

    public var firstError: String? { failures.values.sorted().first }
}

public enum CaptureSync {
    /// Delivers every waiting capture, oldest first. Failures stay queued for the next attempt.
    public static func flush(_ queue: CaptureQueue, to exporter: FolderExporter) -> SyncReport {
        var report = SyncReport()
        let envelopes: [CaptureEnvelope]
        do {
            envelopes = try queue.pending()
        } catch {
            report.failures["queue"] = error.localizedDescription
            return report
        }
        for envelope in envelopes {
            do {
                _ = try exporter.export(envelope)
                try queue.markDelivered(envelope)
                report.delivered.append(envelope.id)
            } catch {
                report.failures[envelope.id] = error.localizedDescription
            }
        }
        return report
    }
}
