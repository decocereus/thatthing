import Foundation

protocol DefaultValue {
    associatedtype Value: Decodable
    static var defaultValue: Value { get }
}

@propertyWrapper
struct Default<Provider: DefaultValue>: Decodable {
    var wrappedValue: Provider.Value

    init(wrappedValue: Provider.Value = Provider.defaultValue) {
        self.wrappedValue = wrappedValue
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        wrappedValue = (try? c.decode(Provider.Value.self)) ?? Provider.defaultValue
    }
}

extension Default: Equatable where Provider.Value: Equatable {}
extension Default: Hashable where Provider.Value: Hashable {}

@propertyWrapper
struct NonBlankDefault<Provider: DefaultValue>: Decodable where Provider.Value == String {
    var wrappedValue: String

    init(wrappedValue: String = Provider.defaultValue) {
        self.wrappedValue = wrappedValue
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let raw = try? c.decode(String.self),
            !raw.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        {
            wrappedValue = raw
        } else {
            wrappedValue = Provider.defaultValue
        }
    }
}

extension NonBlankDefault: Equatable, Hashable {}

@propertyWrapper
struct NonBlank: Decodable, Equatable, Hashable {
    var wrappedValue: String?

    init(wrappedValue: String? = nil) {
        self.wrappedValue = wrappedValue
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let raw = try? c.decode(String.self),
            !raw.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        {
            wrappedValue = raw
        } else {
            wrappedValue = nil
        }
    }
}

@propertyWrapper
struct LossyInt: Decodable, Equatable, Hashable {
    var wrappedValue: Int

    init(wrappedValue: Int = 0) {
        self.wrappedValue = wrappedValue
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let i = try? c.decode(Int.self) {
            wrappedValue = i
        } else if let d = try? c.decode(Double.self) {
            wrappedValue = Int(d)
        } else {
            wrappedValue = 0
        }
    }
}

@propertyWrapper
struct OptionalLossyInt: Decodable, Equatable, Hashable {
    var wrappedValue: Int?

    init(wrappedValue: Int? = nil) {
        self.wrappedValue = wrappedValue
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let i = try? c.decode(Int.self) {
            wrappedValue = i
        } else if let d = try? c.decode(Double.self) {
            wrappedValue = Int(d)
        } else {
            wrappedValue = nil
        }
    }
}

@propertyWrapper
struct LossyOptional<T: Decodable>: Decodable {
    var wrappedValue: T?

    init(wrappedValue: T? = nil) {
        self.wrappedValue = wrappedValue
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        wrappedValue = try? c.decode(T.self)
    }
}

extension LossyOptional: Equatable where T: Equatable {}
extension LossyOptional: Hashable where T: Hashable {}

extension KeyedDecodingContainer {
    func decode<P: DefaultValue>(_ type: Default<P>.Type, forKey key: Key) throws -> Default<P> {
        (try? decodeIfPresent(type, forKey: key)) ?? Default(wrappedValue: P.defaultValue)
    }

    func decode<P: DefaultValue>(_ type: NonBlankDefault<P>.Type, forKey key: Key) throws -> NonBlankDefault<P>
    where P.Value == String {
        (try? decodeIfPresent(type, forKey: key)) ?? NonBlankDefault(wrappedValue: P.defaultValue)
    }

    func decode(_ type: NonBlank.Type, forKey key: Key) throws -> NonBlank {
        (try? decodeIfPresent(type, forKey: key)) ?? NonBlank(wrappedValue: nil)
    }

    func decode(_ type: LossyInt.Type, forKey key: Key) throws -> LossyInt {
        (try? decodeIfPresent(type, forKey: key)) ?? LossyInt(wrappedValue: 0)
    }

    func decode(_ type: OptionalLossyInt.Type, forKey key: Key) throws -> OptionalLossyInt {
        (try? decodeIfPresent(type, forKey: key)) ?? OptionalLossyInt(wrappedValue: nil)
    }

    func decode<T: Decodable>(_ type: LossyOptional<T>.Type, forKey key: Key) throws -> LossyOptional<T> {
        (try? decodeIfPresent(type, forKey: key)) ?? LossyOptional(wrappedValue: nil)
    }
}

enum Defaults {
    enum EmptyString: DefaultValue { static var defaultValue: String { "" } }
    enum False: DefaultValue { static var defaultValue: Bool { false } }
    enum ZeroDouble: DefaultValue { static var defaultValue: Double { 0 } }
    enum OneDouble: DefaultValue { static var defaultValue: Double { 1 } }
    enum EmptyArray<T: Decodable>: DefaultValue { static var defaultValue: [T] { [] } }
    enum EmptyDict<K: Hashable & Decodable, V: Decodable>: DefaultValue { static var defaultValue: [K: V] { [:] } }

    enum LocalOnlySync: DefaultValue { static var defaultValue: SyncStatusSummary { .localOnly } }
    enum UUIDFallback: DefaultValue { static var defaultValue: String { UUID().uuidString } }
    enum LinkType: DefaultValue { static var defaultValue: String { "link" } }
    enum InboxSpace: DefaultValue { static var defaultValue: String { "inbox" } }
    enum ActiveStatus: DefaultValue { static var defaultValue: String { "active" } }
    enum UserSource: DefaultValue { static var defaultValue: String { "user" } }
    enum BrainRoot: DefaultValue { static var defaultValue: String { "brain" } }
    enum CaptureKindNode: DefaultValue { static var defaultValue: String { "capture" } }
    enum UnknownAuth: DefaultValue { static var defaultValue: String { "unknown" } }
    enum LocalProvider: DefaultValue { static var defaultValue: String { "local" } }
    enum AutoProvider: DefaultValue { static var defaultValue: String { "auto" } }
    enum PromptV1: DefaultValue { static var defaultValue: String { "v1" } }
    enum LinkThreshold: DefaultValue { static var defaultValue: Double { 0.72 } }
    enum IdleStatus: DefaultValue { static var defaultValue: String { "idle" } }
    enum CohereModelID: DefaultValue { static var defaultValue: String { "mlx-community/cohere-transcribe-2.0-8bit" } }
    enum CohereDownloadGB: DefaultValue { static var defaultValue: Double { 2.4 } }
    enum DefaultVideoTranscription: DefaultValue { static var defaultValue: VideoTranscriptionSettings { VideoTranscriptionSettings() } }
    enum DefaultVideoTranscriptionStatus: DefaultValue { static var defaultValue: VideoTranscriptionStatus { VideoTranscriptionStatus() } }
    enum DefaultVideoModelDownload: DefaultValue { static var defaultValue: VideoModelDownloadState { VideoModelDownloadState() } }
}

struct ApiErrorBody: Decodable, Equatable {
    @NonBlank var code: String?
    @NonBlank var error: String?
    @NonBlank var details: String?
}

struct DaemonEvent: Decodable, Equatable {
    let kind: String
    let id: String?
    let agent: String?
    let revision: UInt64
}

struct DaemonStatus: Decodable, Equatable {
    var supportsScopedRecall: Bool { (Int(version.split(separator: ".").first ?? "") ?? 0) >= 2 }
    @Default<Defaults.EmptyString> var version: String
    @Default<Defaults.EmptyString> var vaultDir: String
    @Default<Defaults.EmptyString> var deviceName: String
    @LossyInt var captureCount: Int
    @LossyInt var revisitedCount: Int
    @LossyInt var pinnedCount: Int
    @Default<Defaults.EmptyDict<String, Int>> var typeCounts: [String: Int]
    @Default<Defaults.EmptyArray<SpaceCount>> var spaceCounts: [SpaceCount]
    @Default<Defaults.LocalOnlySync> var sync: SyncStatusSummary
    @NonBlank var embeddingModel: String?
    @LossyInt var embeddedCount: Int
    @NonBlank var decisionsProvider: String?

    enum CodingKeys: String, CodingKey {
        case version
        case vaultDir = "vault_dir"
        case deviceName = "device_name"
        case captureCount = "capture_count"
        case revisitedCount = "revisited_count"
        case pinnedCount = "pinned_count"
        case typeCounts = "type_counts"
        case spaceCounts = "space_counts"
        case sync
        case embeddingModel = "embedding_model"
        case embeddedCount = "embedded_count"
        case decisionsProvider = "decisions_provider"
    }

    func spaceName(for slug: String) -> String {
        spaceCounts.first { $0.slug == slug }?.name ?? Format.titleCase(slug: slug)
    }
}

struct SyncStatusSummary: Decodable, Equatable {
    @Default<Defaults.False> var enabled: Bool
    @NonBlank var serverURL: String?
    @NonBlank var vaultID: String?
    @NonBlank var lastSyncAt: String?
    @LossyInt var pendingChanges: Int
    @Default<Defaults.EmptyArray<String>> var conflicts: [String]

    static let localOnly = SyncStatusSummary(
        enabled: false, serverURL: nil, vaultID: nil,
        lastSyncAt: nil, pendingChanges: 0, conflicts: []
    )

    init(
        enabled: Bool, serverURL: String?, vaultID: String?,
        lastSyncAt: String?, pendingChanges: Int, conflicts: [String]
    ) {
        self.enabled = enabled
        self.serverURL = serverURL
        self.vaultID = vaultID
        self.lastSyncAt = lastSyncAt
        self.pendingChanges = pendingChanges
        self.conflicts = conflicts
    }

    enum CodingKeys: String, CodingKey {
        case enabled
        case serverURL = "server_url"
        case vaultID = "vault_id"
        case lastSyncAt = "last_sync_at"
        case pendingChanges = "pending_changes"
        case conflicts
    }
}

struct SpaceCount: Decodable, Identifiable, Equatable {
    var id: String { slug }
    @Default<Defaults.EmptyString> var slug: String
    @NonBlank private var rawName: String?
    @Default<Defaults.EmptyString> var description: String
    @LossyInt var count: Int

    var name: String { rawName ?? Format.titleCase(slug: slug) }

    enum CodingKeys: String, CodingKey {
        case slug
        case rawName = "name"
        case description
        case count
    }
}

protocol CaptureDescribing {
    var id: String { get }
    var type: String { get }
    var title: String { get }
    var author: String? { get }
    var domain: String? { get }
    var thumbnailURL: String? { get }
    var durationSecs: Int? { get }
    var wordCount: Int? { get }
    var summary: String? { get }
    var attachmentPath: String? { get }
    var space: String { get }
    var intent: String { get }
    var tags: [String] { get }
    var sourceURL: String? { get }
    var capturedAt: String { get }
    var confidence: Double? { get }
    var status: String { get }
    var pinned: Bool { get }
    var enrichmentStatus: String? { get }
    var mediaCategory: String? { get }
}

extension CaptureDescribing {
    var kind: CaptureKind { CaptureKind(raw: type) }
    var hasIntent: Bool { !intent.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    var webURL: URL? { sourceURL.flatMap { URL(string: $0) } }

    var displayTitle: String {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "Untitled \(kind.singular.lowercased())" : trimmed
    }

    var displayDomain: String? {
        domain ?? Format.host(sourceURL)
    }
}

/// Where an agent's saved fact came from and how far to trust it.
struct CaptureFact: Decodable, Equatable {
    @NonBlank var source: String?
    @NonBlank var confidence: String?
    @NonBlank var asOf: String?

    enum CodingKeys: String, CodingKey {
        case source, confidence
        case asOf = "as_of"
    }

    var label: String? {
        var parts: [String] = []
        if let source { parts.append("From \(source)") }
        if let confidence { parts.append("\(confidence) confidence") }
        if let asOf { parts.append("as of \(When.day(asOf))") }
        let line = parts.joined(separator: " · ")
        return line.isEmpty ? nil : line.prefix(1).uppercased() + line.dropFirst()
    }
}

struct SourceAnchor: Decodable, Equatable {
    let line: Int
    let endLine: Int
    let seconds: Int?
    let url: String?

    enum CodingKeys: String, CodingKey {
        case line, seconds, url
        case endLine = "end_line"
    }

    var label: String {
        if let seconds, seconds >= 0 {
            return String(format: "%d:%02d", seconds / 60, seconds % 60)
        }
        return line == endLine ? "Line \(line)" : "Lines \(line)–\(endLine)"
    }
}

struct SearchHit: Decodable, Identifiable, Equatable, CaptureDescribing {
    @NonBlankDefault<Defaults.UUIDFallback> var id: String
    @Default<Defaults.LinkType> var type: String
    @Default<Defaults.EmptyString> var title: String
    @NonBlank var author: String?
    @NonBlank var domain: String?
    @NonBlank var thumbnailURL: String?
    @OptionalLossyInt var durationSecs: Int?
    @OptionalLossyInt var wordCount: Int?
    @NonBlank var summary: String?
    @NonBlank var attachmentPath: String?
    @Default<Defaults.InboxSpace> var space: String
    @Default<Defaults.EmptyString> var intent: String
    @Default<Defaults.EmptyArray<String>> var tags: [String]
    @NonBlank var sourceURL: String?
    @Default<Defaults.EmptyString> var capturedAt: String
    @LossyOptional var confidence: Double?
    @NonBlankDefault<Defaults.ActiveStatus> var status: String
    @Default<Defaults.False> var pinned: Bool
    @NonBlank var enrichmentStatus: String?
    @Default<Defaults.ZeroDouble> var score: Double
    @LossyOptional var sourceAnchor: SourceAnchor?
    @Default<Defaults.EmptyString> var snippet: String
    @NonBlank var group: String?
    @NonBlank var mediaCategory: String?
    @LossyInt var linkCount: Int
    @LossyInt var accessCount: Int
    @LossyInt var agentReads: Int
    @NonBlank var lastAgent: String?
    @LossyOptional var lastHandoff: CaptureHandoff?
    @Default<Defaults.False> var superseded: Bool

    enum CodingKeys: String, CodingKey {
        case id, type, title, author, domain
        case thumbnailURL = "thumbnail_url"
        case durationSecs = "duration_secs"
        case wordCount = "word_count"
        case summary
        case attachmentPath = "attachment_path"
        case space, intent, tags
        case sourceURL = "source_url"
        case capturedAt = "captured_at"
        case confidence, status, pinned
        case enrichmentStatus = "enrichment_status"
        case sourceAnchor = "source_anchor"
        case score, snippet, group
        case mediaCategory = "media_category"
        case linkCount = "link_count"
        case accessCount = "access_count"
        case agentReads = "agent_reads"
        case lastAgent = "last_agent"
        case lastHandoff = "last_handoff"
        case superseded
    }
}

struct CaptureFrontmatter: Decodable, Equatable, CaptureDescribing {
    @Default<Defaults.EmptyString> var id: String
    @Default<Defaults.LinkType> var type: String
    @Default<Defaults.EmptyString> var title: String
    @NonBlank var author: String?
    @NonBlank var sourceURL: String?
    @NonBlank var domain: String?
    @NonBlank var thumbnailURL: String?
    @OptionalLossyInt var durationSecs: Int?
    @OptionalLossyInt var wordCount: Int?
    @NonBlank var summary: String?
    @NonBlank var attachmentPath: String?
    @Default<Defaults.EmptyString> var capturedAt: String
    @Default<Defaults.InboxSpace> var space: String
    @Default<Defaults.EmptyString> var intent: String
    @Default<Defaults.EmptyArray<String>> var tags: [String]
    @LossyOptional var confidence: Double?
    @NonBlankDefault<Defaults.ActiveStatus> var status: String
    @Default<Defaults.False> var pinned: Bool
    @NonBlank var enrichmentStatus: String?
    @NonBlank var group: String?
    @NonBlank var mediaCategory: String?
    @Default<Defaults.EmptyArray<CaptureLink>> var links: [CaptureLink]
    @Default<Defaults.EmptyArray<CaptureHandoff>> var handoffs: [CaptureHandoff]
    @LossyOptional var fact: CaptureFact?

    enum CodingKeys: String, CodingKey {
        case id, type, title, author
        case sourceURL = "source_url"
        case domain
        case thumbnailURL = "thumbnail_url"
        case durationSecs = "duration_secs"
        case wordCount = "word_count"
        case summary
        case attachmentPath = "attachment_path"
        case capturedAt = "captured_at"
        case space, intent, tags, confidence, status, pinned
        case enrichmentStatus = "enrichment_status"
        case group
        case mediaCategory = "media_category"
        case links, handoffs, fact
    }
}

struct CaptureItemResponse: Decodable, Equatable {
    let frontmatter: CaptureFrontmatter
    @Default<Defaults.EmptyString> var body: String
}

struct CapturePage: Equatable {
    let items: [SearchHit]
    let nextCursor: String?
}

struct CaptureRequestPayload: Encodable {
    var mobileId: String?
    var mobileCreatedAt: String?
    var content: String
    var intent: String
    var title: String?
    var author: String?
    var sourceUrl: String?
    var thumbnailUrl: String?
    var space: String?
    var captureType: String?
    var tags: [String] = []
    var attachmentBase64: String?
    var attachmentExt: String?
    var skipEnrich: Bool?
    var asyncEnrich: Bool?
    var ocrText: String? = nil
}

struct CapturePatch: Encodable {
    var title: String?
    var space: String?
    var intent: String?
    var tags: [String]?
    var status: String?
    var pinned: Bool?
    var type: String?
    var body: String?
    var ocrText: String?
}

struct PreviewResponse: Decodable, Equatable {
    @Default<Defaults.EmptyString> var url: String
    @NonBlank var captureType: String?
    @NonBlank var title: String?
    @NonBlank var author: String?
    @NonBlank var domain: String?
    @NonBlank var thumbnailURL: String?
    @OptionalLossyInt var durationSecs: Int?
    @NonBlank var summary: String?
    @NonBlank var alreadySavedID: String?
    @NonBlank var suggestedSpace: String?

    enum CodingKeys: String, CodingKey {
        case url
        case captureType = "capture_type"
        case title, author, domain
        case thumbnailURL = "thumbnail_url"
        case durationSecs = "duration_secs"
        case summary
        case alreadySavedID = "already_saved_id"
        case suggestedSpace = "suggested_space"
    }
}

struct ScanReport: Decodable, Equatable {
    @Default<Defaults.EmptyArray<HarnessReport>> var harnesses: [HarnessReport]
}

struct HarnessReport: Decodable, Identifiable, Equatable {
    var id: String { slug }
    @NonBlank private var rawID: String?
    @Default<Defaults.EmptyString> var displayName: String
    @Default<Defaults.False> var detected: Bool
    @Default<Defaults.False> var isEngramConnected: Bool

    var slug: String { rawID ?? AgentCatalog.slug(fromName: displayName) }

    enum CodingKeys: String, CodingKey {
        case rawID = "id"
        case displayName = "display_name"
        case detected
        case isEngramConnected = "engram_connected"
    }
}

struct SyncCycleReport: Decodable, Equatable {
    @LossyInt var pulled: Int
    @LossyInt var pushed: Int
    @Default<Defaults.EmptyArray<String>> var conflicts: [String]
}
