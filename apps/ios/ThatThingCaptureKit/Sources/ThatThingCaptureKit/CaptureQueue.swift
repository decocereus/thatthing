import Foundation

public enum CaptureQueueError: Error, Equatable, LocalizedError {
    case empty
    case lockUnavailable(Int32)
    case appGroupUnavailable(String)

    public var errorDescription: String? {
        switch self {
        case .empty: "Add a link, some text or an image first."
        case .lockUnavailable(let code): "Couldn't lock the capture queue (errno \(code))."
        case .appGroupUnavailable(let group): "The shared container \(group) is missing. Check the App Group entitlement."
        }
    }
}

public enum EnqueueResult: Equatable, Sendable {
    /// A new capture was written to the queue.
    case queued(CaptureEnvelope)
    /// The same payload was still waiting; its intent was replaced by the newer one.
    case merged(CaptureEnvelope)
    /// The same payload with the same intent is already waiting or was delivered recently.
    case duplicate(existingID: String)

    public var envelope: CaptureEnvelope? {
        switch self {
        case .queued(let envelope), .merged(let envelope): envelope
        case .duplicate: nil
        }
    }
}

/// Durable on-disk queue shared by the app and the share extension through the App Group container.
///
/// Layout under `directory`:
/// - `pending/<id>.thatthingcapture`: one atomically written file per capture, same format the Mac reads.
/// - `delivered.json`: recent deliveries (id + fingerprint) used for dedup.
/// - `quarantine/`: pending files that failed to decode, kept for inspection instead of being deleted.
public final class CaptureQueue: Sendable {
    public let directory: URL
    public let dedupWindow: TimeInterval
    public let ledgerLimit: Int
    private let now: @Sendable () -> Date
    private let lock: FileLock

    public init(
        directory: URL,
        dedupWindow: TimeInterval = 24 * 60 * 60,
        ledgerLimit: Int = 500,
        now: @escaping @Sendable () -> Date = { Date() }
    ) {
        self.directory = directory
        self.dedupWindow = dedupWindow
        self.ledgerLimit = ledgerLimit
        self.now = now
        self.lock = FileLock(url: directory.appendingPathComponent(".lock"))
    }

    public static func shared() throws -> CaptureQueue {
        let container = try AppGroup.containerURL()
        return CaptureQueue(directory: container.appendingPathComponent("CaptureQueue", isDirectory: true))
    }

    var pendingDirectory: URL { directory.appendingPathComponent("pending", isDirectory: true) }
    var quarantineDirectory: URL { directory.appendingPathComponent("quarantine", isDirectory: true) }
    var ledgerURL: URL { directory.appendingPathComponent("delivered.json") }

    @discardableResult
    public func enqueue(_ draft: CaptureDraft, id: UUID = UUID()) throws -> EnqueueResult {
        guard !draft.isEmpty else { throw CaptureQueueError.empty }
        try prepareDirectories()
        let candidate = CaptureEnvelope(draft: draft, id: id, createdAt: now())
        let fingerprint = candidate.fingerprint
        return try lock.withLock {
            if let waiting = try loadPending().first(where: { $0.fingerprint == fingerprint }) {
                guard !candidate.intent.isEmpty, candidate.intent != waiting.intent else {
                    return .duplicate(existingID: waiting.id)
                }
                var merged = candidate
                merged.createdAt = waiting.createdAt
                try write(merged)
                try removeFile(named: waiting.fileName)
                return .merged(merged)
            }
            let cutoff = now().addingTimeInterval(-dedupWindow)
            let recent = try loadLedger().filter { $0.deliveredAt >= cutoff && $0.fingerprint == fingerprint }
            if let match = recent.last, candidate.intent.isEmpty || recent.contains(where: { $0.intent == candidate.intent }) {
                return .duplicate(existingID: match.id)
            }
            try write(candidate)
            return .queued(candidate)
        }
    }

    /// Waiting captures, oldest first.
    public func pending() throws -> [CaptureEnvelope] {
        try prepareDirectories()
        return try lock.withLock { try loadPending() }
    }

    public func pendingCount() -> Int {
        let names = (try? FileManager.default.contentsOfDirectory(atPath: pendingDirectory.path)) ?? []
        return names.filter { $0.hasSuffix(".\(CaptureEnvelope.fileExtension)") && !$0.hasPrefix(".") }.count
    }

    /// Drops a waiting capture without delivering it.
    public func discard(id: String) throws {
        try lock.withLock { try removeFile(named: "\(id).\(CaptureEnvelope.fileExtension)") }
    }

    /// Records a delivery and removes the capture from the pending folder.
    public func markDelivered(_ envelope: CaptureEnvelope) throws {
        try prepareDirectories()
        try lock.withLock {
            var ledger = try loadLedger()
            ledger.removeAll { $0.id == envelope.id }
            ledger.append(
                DeliveredRecord(id: envelope.id, fingerprint: envelope.fingerprint, intent: envelope.intent, deliveredAt: now()))
            let cutoff = now().addingTimeInterval(-max(dedupWindow, 7 * 24 * 60 * 60))
            ledger.removeAll { $0.deliveredAt < cutoff }
            if ledger.count > ledgerLimit { ledger.removeFirst(ledger.count - ledgerLimit) }
            let encoder = JSONEncoder()
            encoder.dateEncodingStrategy = .secondsSince1970
            try encoder.encode(ledger).write(to: ledgerURL, options: .atomic)
            try removeFile(named: envelope.fileName)
        }
    }

    private func prepareDirectories() throws {
        for url in [directory, pendingDirectory, quarantineDirectory] {
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        }
    }

    private func write(_ envelope: CaptureEnvelope) throws {
        let target = pendingDirectory.appendingPathComponent(envelope.fileName)
        try envelope.encoded().write(to: target, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }

    private func removeFile(named name: String) throws {
        let url = pendingDirectory.appendingPathComponent(name)
        if FileManager.default.fileExists(atPath: url.path) {
            try FileManager.default.removeItem(at: url)
        }
    }

    private func loadPending() throws -> [CaptureEnvelope] {
        let urls = try FileManager.default.contentsOfDirectory(at: pendingDirectory, includingPropertiesForKeys: nil)
        var envelopes: [CaptureEnvelope] = []
        for url in urls where url.pathExtension == CaptureEnvelope.fileExtension && !url.lastPathComponent.hasPrefix(".") {
            do {
                envelopes.append(try CaptureEnvelope.decode(Data(contentsOf: url)))
            } catch {
                let destination = quarantineDirectory.appendingPathComponent(url.lastPathComponent)
                try? FileManager.default.removeItem(at: destination)
                try? FileManager.default.moveItem(at: url, to: destination)
            }
        }
        return envelopes.sorted {
            ($0.createdDate ?? .distantPast, $0.id) < ($1.createdDate ?? .distantPast, $1.id)
        }
    }

    private func loadLedger() throws -> [DeliveredRecord] {
        guard let data = try? Data(contentsOf: ledgerURL) else { return [] }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return (try? decoder.decode([DeliveredRecord].self, from: data)) ?? []
    }
}

struct DeliveredRecord: Codable, Equatable {
    var id: String
    var fingerprint: String
    var intent: String
    var deliveredAt: Date
}

public enum AppGroup {
    public static let identifier = "group.app.thatthing.capture"

    public static func containerURL() throws -> URL {
        guard let url = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: identifier) else {
            throw CaptureQueueError.appGroupUnavailable(identifier)
        }
        return url
    }

    public static var defaults: UserDefaults {
        UserDefaults(suiteName: identifier) ?? .standard
    }
}
