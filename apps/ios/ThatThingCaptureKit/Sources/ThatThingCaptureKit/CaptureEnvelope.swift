import CryptoKit
import Foundation

/// One capture on disk, as `<id>.thatthingcapture`. This is the wire format the Mac importer reads.
public struct CaptureEnvelope: Codable, Equatable, Sendable {
    public static let currentVersion = 1
    public static let fileExtension = "thatthingcapture"

    public var version: Int
    public var id: String
    public var createdAt: String
    public var content: String
    public var intent: String
    public var sourceURL: String?
    public var imagePNGBase64: String?

    public init(
        version: Int = CaptureEnvelope.currentVersion,
        id: String,
        createdAt: String,
        content: String,
        intent: String,
        sourceURL: String? = nil,
        imagePNGBase64: String? = nil
    ) {
        self.version = version
        self.id = id
        self.createdAt = createdAt
        self.content = content
        self.intent = intent
        self.sourceURL = sourceURL
        self.imagePNGBase64 = imagePNGBase64
    }

    public init(draft: CaptureDraft, id: UUID = UUID(), createdAt: Date = Date()) {
        self.init(
            id: id.uuidString,
            createdAt: CaptureEnvelope.formatDate(createdAt),
            content: draft.content,
            intent: draft.intent,
            sourceURL: draft.sourceURL?.absoluteString,
            imagePNGBase64: draft.imagePNG?.base64EncodedString()
        )
    }

    public var fileName: String { "\(id).\(Self.fileExtension)" }

    public var createdDate: Date? { Self.parseDate(createdAt) }

    public var hasImage: Bool { imagePNGBase64 != nil }

    public var draft: CaptureDraft {
        CaptureDraft(
            content: content,
            intent: intent,
            sourceURL: sourceURL.flatMap(URL.init(string:)),
            imagePNG: imagePNGBase64.flatMap { Data(base64Encoded: $0) }
        )
    }

    /// Identity of the captured payload, ignoring id, time and intent. Used for dedup.
    public var fingerprint: String {
        var hasher = SHA256()
        for part in [
            content.trimmingCharacters(in: .whitespacesAndNewlines),
            sourceURL.map(Self.normalizedURLString) ?? "",
            imagePNGBase64 ?? "",
        ] {
            hasher.update(data: Data(part.utf8))
            hasher.update(data: Data([0]))
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    public func encoded() throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return try encoder.encode(self)
    }

    public static func decode(_ data: Data) throws -> CaptureEnvelope {
        let envelope = try JSONDecoder().decode(CaptureEnvelope.self, from: data)
        try envelope.validate()
        return envelope
    }

    public func validate() throws {
        guard version == Self.currentVersion else { throw CaptureEnvelopeError.unsupportedVersion(version) }
        guard UUID(uuidString: id) != nil else { throw CaptureEnvelopeError.invalidID(id) }
        guard createdDate != nil else { throw CaptureEnvelopeError.invalidDate(createdAt) }
        if let imagePNGBase64, Data(base64Encoded: imagePNGBase64) == nil {
            throw CaptureEnvelopeError.invalidImage
        }
        let hasText = !content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        guard hasText || sourceURL != nil || imagePNGBase64 != nil else { throw CaptureEnvelopeError.empty }
    }

    public static func formatDate(_ date: Date) -> String {
        date.formatted(.iso8601)
    }

    public static func parseDate(_ string: String) -> Date? {
        if let date = try? Date(string, strategy: .iso8601) { return date }
        return try? Date(string, strategy: Date.ISO8601FormatStyle(includingFractionalSeconds: true))
    }

    static func normalizedURLString(_ string: String) -> String {
        var trimmed = string.trimmingCharacters(in: .whitespacesAndNewlines)
        while trimmed.hasSuffix("/") { trimmed.removeLast() }
        guard var components = URLComponents(string: trimmed) else { return trimmed }
        components.scheme = components.scheme?.lowercased()
        components.host = components.host?.lowercased()
        return components.string ?? trimmed
    }
}

public enum CaptureEnvelopeError: Error, Equatable, LocalizedError {
    case unsupportedVersion(Int)
    case invalidID(String)
    case invalidDate(String)
    case invalidImage
    case empty

    public var errorDescription: String? {
        switch self {
        case .unsupportedVersion(let version): "Unsupported capture version \(version)."
        case .invalidID(let id): "Capture id \(id) is not a UUID."
        case .invalidDate(let date): "Capture date \(date) is not ISO 8601."
        case .invalidImage: "Capture image is not valid base64."
        case .empty: "Capture has no text, link or image."
        }
    }
}
