import Foundation

// MARK: - Defensive decoding

/// Every daemon model decodes through string keys with a fallback, so a missing,
/// null, or mistyped field never fails the whole response.
struct AnyKey: CodingKey {
    var stringValue: String
    var intValue: Int? { nil }

    init(_ string: String) { stringValue = string }
    init?(stringValue: String) { self.stringValue = stringValue }
    init?(intValue: Int) { nil }
}

extension KeyedDecodingContainer where K == AnyKey {
    func value<T: Decodable>(_ key: String, or fallback: T) -> T {
        (try? decodeIfPresent(T.self, forKey: AnyKey(key))) ?? fallback
    }

    func optional<T: Decodable>(_ key: String) -> T? {
        try? decodeIfPresent(T.self, forKey: AnyKey(key))
    }

    /// A string that is present and not blank.
    func text(_ key: String) -> String? {
        guard let raw: String = optional(key) else { return nil }
        return raw.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : raw
    }

    /// An integer that the daemon may send as an int or a float.
    func int(_ key: String) -> Int? {
        if let int: Int = optional(key) { return int }
        if let double: Double = optional(key) { return Int(double) }
        return nil
    }
}

extension Decoder {
    func fields() throws -> KeyedDecodingContainer<AnyKey> {
        try container(keyedBy: AnyKey.self)
    }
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
    let version: String
    let vaultDir: String
    let deviceID: String
    let deviceName: String
    let captureCount: Int
    let pinnedCount: Int
    let typeCounts: [String: Int]
    let spaceCounts: [SpaceCount]
    let sync: SyncStatusSummary
    let embeddingModel: String?
    let embeddedCount: Int
    let decisionsProvider: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        embeddingModel = c.text("embedding_model")
        embeddedCount = c.int("embedded_count") ?? 0
        decisionsProvider = c.text("decisions_provider")
        version = c.value("version", or: "")
        vaultDir = c.value("vault_dir", or: "")
        deviceID = c.value("device_id", or: "")
        deviceName = c.value("device_name", or: "")
        captureCount = c.int("capture_count") ?? 0
        pinnedCount = c.int("pinned_count") ?? 0
        typeCounts = c.value("type_counts", or: [:])
        spaceCounts = c.value("space_counts", or: [])
        sync = c.value("sync", or: .localOnly)
    }

    func spaceName(for slug: String) -> String {
        spaceCounts.first { $0.slug == slug }?.name ?? Format.titleCase(slug: slug)
    }

    func count(of kind: CaptureKind) -> Int {
        typeCounts.reduce(0) { $0 + (CaptureKind(raw: $1.key) == kind ? $1.value : 0) }
    }
}

struct SyncStatusSummary: Decodable, Equatable {
    let enabled: Bool
    let serverURL: String?
    let vaultID: String?
    let lastSyncedRev: Int
    let lastSyncAt: String?
    let pendingChanges: Int
    let conflicts: [String]

    static let localOnly = SyncStatusSummary(
        enabled: false, serverURL: nil, vaultID: nil, lastSyncedRev: 0,
        lastSyncAt: nil, pendingChanges: 0, conflicts: []
    )

    init(
        enabled: Bool, serverURL: String?, vaultID: String?, lastSyncedRev: Int,
        lastSyncAt: String?, pendingChanges: Int, conflicts: [String]
    ) {
        self.enabled = enabled
        self.serverURL = serverURL
        self.vaultID = vaultID
        self.lastSyncedRev = lastSyncedRev
        self.lastSyncAt = lastSyncAt
        self.pendingChanges = pendingChanges
        self.conflicts = conflicts
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        enabled = c.value("enabled", or: false)
        serverURL = c.text("server_url")
        vaultID = c.text("vault_id")
        lastSyncedRev = c.int("last_synced_rev") ?? 0
        lastSyncAt = c.text("last_sync_at")
        pendingChanges = c.int("pending_changes") ?? 0
        conflicts = c.value("conflicts", or: [])
    }
}

struct SpaceCount: Decodable, Identifiable, Equatable {
    var id: String { slug }
    let slug: String
    let name: String
    let description: String
    let count: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        let slug = c.value("slug", or: "")
        self.slug = slug
        name = c.text("name") ?? Format.titleCase(slug: slug)
        description = c.value("description", or: "")
        count = c.int("count") ?? 0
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
    var isArchived: Bool { status.lowercased() == "archived" }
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
    let id: String
    let type: String
    let title: String
    let author: String?
    let domain: String?
    let thumbnailURL: String?
    let durationSecs: Int?
    let wordCount: Int?
    let summary: String?
    let attachmentPath: String?
    let space: String
    let intent: String
    let tags: [String]
    let sourceURL: String?
    let capturedAt: String
    let confidence: Double?
    let status: String
    let pinned: Bool
    /// Background enrichment state: "pending", "done", "failed", or nil.
    let enrichmentStatus: String?
    let score: Double
    let snippet: String
    let group: String?
    let mediaCategory: String?
    /// Links in and out. Zero when the daemon omits it.
    let linkCount: Int
    /// Opens from the app and agents combined.
    let accessCount: Int
    /// Reads by agents over MCP. Zero when the daemon omits it.
    let agentReads: Int
    /// The agent that read it last, as it named itself ("claude-code").
    let lastAgent: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        group = c.text("group")
        mediaCategory = c.text("media_category")
        linkCount = c.int("link_count") ?? 0
        accessCount = c.int("access_count") ?? 0
        agentReads = c.int("agent_reads") ?? 0
        lastAgent = c.text("last_agent")
        id = c.text("id") ?? UUID().uuidString
        type = c.value("type", or: "link")
        title = c.value("title", or: "")
        author = c.text("author")
        domain = c.text("domain")
        thumbnailURL = c.text("thumbnail_url")
        durationSecs = c.int("duration_secs")
        wordCount = c.int("word_count")
        summary = c.text("summary")
        attachmentPath = c.text("attachment_path")
        space = c.value("space", or: "inbox")
        intent = c.value("intent", or: "")
        tags = c.value("tags", or: [])
        sourceURL = c.text("source_url")
        capturedAt = c.value("captured_at", or: "")
        confidence = c.optional("confidence")
        status = c.text("status") ?? "active"
        pinned = c.value("pinned", or: false)
        enrichmentStatus = c.text("enrichment_status")
        score = c.value("score", or: 0)
        snippet = c.value("snippet", or: "")
    }
}

struct CaptureFrontmatter: Decodable, Equatable, CaptureDescribing {
    let id: String
    let type: String
    let title: String
    let author: String?
    let sourceURL: String?
    let domain: String?
    let thumbnailURL: String?
    let durationSecs: Int?
    let wordCount: Int?
    let summary: String?
    let attachmentPath: String?
    let capturedAt: String
    let space: String
    let intent: String
    let tags: [String]
    let confidence: Double?
    let status: String
    let pinned: Bool
    /// Background enrichment state: "pending", "done", "failed", or nil.
    let enrichmentStatus: String?
    let group: String?
    let mediaCategory: String?
    let links: [CaptureLink]
    let handoffs: [CaptureHandoff]

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        group = c.text("group")
        mediaCategory = c.text("media_category")
        links = c.value("links", or: [])
        handoffs = c.value("handoffs", or: [])
        id = c.value("id", or: "")
        type = c.value("type", or: "link")
        title = c.value("title", or: "")
        author = c.text("author")
        sourceURL = c.text("source_url")
        domain = c.text("domain")
        thumbnailURL = c.text("thumbnail_url")
        durationSecs = c.int("duration_secs")
        wordCount = c.int("word_count")
        summary = c.text("summary")
        attachmentPath = c.text("attachment_path")
        capturedAt = c.value("captured_at", or: "")
        space = c.value("space", or: "inbox")
        intent = c.value("intent", or: "")
        tags = c.value("tags", or: [])
        confidence = c.optional("confidence")
        status = c.text("status") ?? "active"
        pinned = c.value("pinned", or: false)
        enrichmentStatus = c.text("enrichment_status")
    }
}

struct CaptureItemResponse: Decodable, Equatable {
    let frontmatter: CaptureFrontmatter
    let body: String
    let relPath: String

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        frontmatter = try c.decode(CaptureFrontmatter.self, forKey: AnyKey("frontmatter"))
        body = c.value("body", or: "")
        relPath = c.value("rel_path", or: "")
    }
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
    let url: String
    let captureType: String?
    let title: String?
    let author: String?
    let domain: String?
    let thumbnailURL: String?
    let durationSecs: Int?
    let summary: String?
    let alreadySavedID: String?
    let suggestedSpace: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        url = c.value("url", or: "")
        captureType = c.text("capture_type") ?? c.text("type")
        title = c.text("title")
        author = c.text("author")
        domain = c.text("domain")
        thumbnailURL = c.text("thumbnail_url")
        durationSecs = c.int("duration_secs")
        summary = c.text("summary")
        alreadySavedID = c.text("already_saved_id")
        suggestedSpace = c.text("suggested_space")
    }
}

// MARK: - Agents

struct ScanReport: Decodable, Equatable {
    let harnesses: [HarnessReport]

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        harnesses = c.value("harnesses", or: [])
    }
}

struct HarnessReport: Decodable, Identifiable, Equatable {
    var id: String { slug }
    let slug: String
    let displayName: String
    let detected: Bool
    let engramConnected: Bool?
    let rootDir: String
    let mcps: [McpServerDef]

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        let name = c.value("display_name", or: "")
        displayName = name
        slug = c.text("id") ?? AgentCatalog.slug(fromName: name)
        detected = c.value("detected", or: false)
        engramConnected = c.optional("engram_connected")
        rootDir = c.value("root_dir", or: "")
        mcps = c.value("mcps", or: [])
    }

    /// Connected when the daemon says so, or when an `engram` server is already listed.
    var isEngramConnected: Bool {
        engramConnected == true || mcps.contains { $0.name.lowercased() == "engram" }
    }
}

struct McpServerDef: Decodable, Equatable {
    let name: String
    let enabled: Bool

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        name = c.value("name", or: "")
        enabled = c.value("enabled", or: true)
    }
}

// MARK: - Sync

struct SyncCycleReport: Decodable {
    let pulled: Int
    let pushed: Int
    let conflicts: [String]
    let latestRev: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        pulled = c.int("pulled") ?? 0
        pushed = c.int("pushed") ?? 0
        conflicts = c.value("conflicts", or: [])
        latestRev = c.int("latest_rev") ?? 0
    }
}
