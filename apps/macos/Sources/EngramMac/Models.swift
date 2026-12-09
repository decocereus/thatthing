import Foundation

// MARK: - Defensive decoding

/// Value provider for `@Default` so missing, `null`, or mistyped fields never fail a daemon decode.
protocol DefaultValue {
    associatedtype Value: Decodable
    static var defaultValue: Value { get }
}

/// Decodes a value defensively, falling back to `Provider.defaultValue` when the key is missing,
/// `null`, or has an unexpected JSON type.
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

/// Decodes a non-blank string, treating missing, `null`, whitespace-only, or mistyped values as `Provider.defaultValue`.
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

/// Decodes an optional string where missing, `null`, blank/whitespace-only, or mistyped values become `nil`.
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

/// Decodes an integer that may arrive as a JSON integer or float, defaulting to `0`.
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

/// Decodes an optional integer that may arrive as a JSON integer or float, defaulting to `nil`.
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

/// Decodes an optional value defensively, treating missing, `null`, or mistyped values as `nil`.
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

// MARK: - API error envelope

struct ApiErrorBody: Decodable, Equatable {
    @NonBlank var code: String?
    @NonBlank var error: String?
    @NonBlank var details: String?
}

// MARK: - Status

/// One event from the daemon's `GET /api/events` stream. `revision` grows by one per vault change.
struct DaemonEvent: Decodable, Equatable {
    let kind: String
    let id: String?
    /// The agent behind an `agent_read` event.
    let agent: String?
    let revision: UInt64
}

struct DaemonStatus: Decodable, Equatable {
    @Default<Defaults.EmptyString> var version: String
    @Default<Defaults.EmptyString> var vaultDir: String
    @Default<Defaults.EmptyString> var deviceName: String
    @LossyInt var captureCount: Int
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

// MARK: - Captures

/// The fields a list row and a full capture share, so cards, the HUD, and the
/// reader use the same derived values.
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
    /// What an image shows ("ui-design", "receipt"), set when Engram files a screenshot.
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
    /// Background enrichment state: "pending", "done", "failed", or nil.
    @NonBlank var enrichmentStatus: String?
    @Default<Defaults.ZeroDouble> var score: Double
    @Default<Defaults.EmptyString> var snippet: String
    @NonBlank var group: String?
    @NonBlank var mediaCategory: String?
    /// Links in and out. Zero when the daemon omits it.
    @LossyInt var linkCount: Int
    /// Opens from the app and agents combined.
    @LossyInt var accessCount: Int
    /// Reads by agents over MCP. Zero when the daemon omits it.
    @LossyInt var agentReads: Int
    /// The agent that read it last, as it named itself ("claude-code").
    @NonBlank var lastAgent: String?
    /// Most recent handoff recorded on this capture, avoiding N+1 detail fetches in Ask.
    @LossyOptional var lastHandoff: CaptureHandoff?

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
        case score, snippet, group
        case mediaCategory = "media_category"
        case linkCount = "link_count"
        case accessCount = "access_count"
        case agentReads = "agent_reads"
        case lastAgent = "last_agent"
        case lastHandoff = "last_handoff"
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
    /// Background enrichment state: "pending", "done", "failed", or nil.
    @NonBlank var enrichmentStatus: String?
    @NonBlank var group: String?
    @NonBlank var mediaCategory: String?
    @Default<Defaults.EmptyArray<CaptureLink>> var links: [CaptureLink]
    @Default<Defaults.EmptyArray<CaptureHandoff>> var handoffs: [CaptureHandoff]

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
        case links, handoffs
    }
}

struct CaptureItemResponse: Decodable, Equatable {
    let frontmatter: CaptureFrontmatter
    @Default<Defaults.EmptyString> var body: String
}

/// One cursor-paginated slice of captures returned from `GET /api/v1/captures`.
struct CapturePage: Equatable {
    let items: [SearchHit]
    let nextCursor: String?
}

/// Encoded with `.convertToSnakeCase`; nil fields are omitted.
struct CaptureRequestPayload: Encodable {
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
    /// True keeps `content` exactly as sent; the daemon skips its network fetch.
    var skipEnrich: Bool?
    /// True saves right away and lets the daemon fetch the link in the background.
    var asyncEnrich: Bool?
    /// Text Vision read out of the attached image. The daemon saves it under `## Text in Image`.
    var ocrText: String? = nil
}

/// A partial update. Only the fields that are set reach the daemon.
struct CapturePatch: Encodable {
    var title: String?
    var space: String?
    var intent: String?
    var tags: [String]?
    var status: String?
    var pinned: Bool?
    var type: String?
    var body: String?
    /// Adds a `## Text in Image` section below the note, once. The rest of the body is kept.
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

// MARK: - Agents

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

// MARK: - Sync

struct SyncCycleReport: Decodable, Equatable {
    @LossyInt var pulled: Int
    @LossyInt var pushed: Int
    @Default<Defaults.EmptyArray<String>> var conflicts: [String]
}
