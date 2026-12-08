import Foundation

// Types for the routes the Graphite Quiet screens use: links, hand-offs, the brain graph,
// related captures, Ask (SSE), and the agent bridge. All keys are snake_case on the wire.

struct CaptureLink: Decodable, Equatable, Hashable {
    let target: String
    let targetKind: String
    let reason: String?
    /// "auto", "agent" or "user".
    let source: String
    let weight: Double

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        target = c.value("target", or: "")
        targetKind = c.text("target_kind") ?? "capture"
        reason = c.text("reason")
        source = c.text("source") ?? "user"
        weight = c.value("weight", or: 1)
    }
}

struct CaptureHandoff: Decodable, Equatable, Hashable {
    let harness: String
    let threadID: String?
    let threadURL: String?
    let startedAt: String

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        harness = c.value("harness", or: "")
        threadID = c.text("thread_id")
        threadURL = c.text("thread_url")
        startedAt = c.value("started_at", or: "")
    }
}

struct RelatedHit: Decodable, Identifiable, Equatable {
    var id: String { hit.id }
    let hit: SearchHit
    let similarity: Double?
    let explicitLink: CaptureLink?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        hit = try c.decode(SearchHit.self, forKey: AnyKey("hit"))
        similarity = c.optional("similarity")
        explicitLink = c.optional("explicit_link")
    }
}

struct AccessReport: Decodable, Equatable {
    let id: String
    let accessCount: Int
    let agentReads: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        id = c.value("id", or: "")
        accessCount = c.int("access_count") ?? 0
        agentReads = c.int("agent_reads") ?? 0
    }
}

// MARK: - Brain

struct BrainGraph: Decodable, Equatable {
    let root: String
    let breadcrumbs: [BrainCrumb]
    let totalCaptures: Int
    let totalLinks: Int
    /// "seed" (<15), "sprouting" (<100), "forming" (<500), "dense".
    let growthStage: String
    let nodes: [BrainNode]
    let edges: [BrainEdge]
    let crossAreaAnchors: [CrossAreaAnchor]

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        root = c.value("root", or: "brain")
        breadcrumbs = c.value("breadcrumbs", or: [])
        totalCaptures = c.int("total_captures") ?? 0
        totalLinks = c.int("total_links") ?? 0
        growthStage = c.value("growth_stage", or: "seed")
        nodes = c.value("nodes", or: [])
        edges = c.value("edges", or: [])
        crossAreaAnchors = c.value("cross_area_anchors", or: [])
    }
}

struct BrainCrumb: Decodable, Equatable, Hashable {
    let root: String
    let label: String

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        root = c.value("root", or: "")
        label = c.value("label", or: "")
    }
}

struct BrainNode: Decodable, Equatable, Identifiable {
    let id: String
    /// "space", "group" or "capture".
    let kind: String
    let label: String
    let space: String
    let group: String?
    let captureType: String?
    let x: Double
    let y: Double
    let z: Double
    let maturity: Double
    let itemCount: Int
    let accessCount: Int
    let agentReads: Int
    let linkCount: Int
    let hasChildren: Bool
    /// Distinct groups inside an area. Zero for groups and captures.
    let groupCount: Int
    let summary: String?
    let intent: String?

    var isCapture: Bool { kind == "capture" }

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        id = c.value("id", or: UUID().uuidString)
        kind = c.value("kind", or: "capture")
        label = c.value("label", or: "")
        space = c.value("space", or: "inbox")
        group = c.text("group")
        captureType = c.text("capture_type")
        x = c.value("x", or: 0)
        y = c.value("y", or: 0)
        z = c.value("z", or: 0)
        maturity = c.value("maturity", or: 0)
        itemCount = c.int("item_count") ?? 0
        accessCount = c.int("access_count") ?? 0
        agentReads = c.int("agent_reads") ?? 0
        linkCount = c.int("link_count") ?? 0
        hasChildren = c.value("has_children", or: false)
        groupCount = c.int("group_count") ?? 0
        summary = c.text("summary")
        intent = c.text("intent")
    }
}

struct BrainEdge: Decodable, Equatable, Hashable {
    let source: String
    let target: String
    let targetKind: String
    let linkSource: String
    let weight: Double
    let crossArea: Bool

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        source = c.value("source", or: "")
        target = c.value("target", or: "")
        targetKind = c.text("target_kind") ?? "capture"
        linkSource = c.text("link_source") ?? "auto"
        weight = c.value("weight", or: 1)
        crossArea = c.value("cross_area", or: false)
    }
}

struct CrossAreaAnchor: Decodable, Equatable, Hashable {
    let space: String
    let label: String
    let x: Double
    let y: Double
    let z: Double
    let edgeCount: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        space = c.value("space", or: "")
        label = c.value("label", or: "")
        x = c.value("x", or: 0)
        y = c.value("y", or: 0)
        z = c.value("z", or: 0)
        edgeCount = c.int("edge_count") ?? 0
    }
}

// MARK: - Agent bridge

/// One harness Engram can ask through or hand off to. Ids here are bridge ids
/// (`claude`, `codex`, `opencode`, `t3-code`), not MCP harness ids (`claude-code`).
struct HarnessStatus: Decodable, Equatable, Identifiable {
    let id: String
    let name: String
    let installed: Bool
    let version: String?
    let authState: String
    let authDetail: String?
    let loginCommand: String?
    let supportsAsk: Bool
    let supportsHandoff: Bool

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        id = c.value("id", or: "")
        name = c.value("name", or: "")
        installed = c.value("installed", or: false)
        version = c.text("version")
        authState = c.value("auth_state", or: "unknown")
        authDetail = c.text("auth_detail")
        loginCommand = c.text("login_command")
        supportsAsk = c.value("supports_ask", or: false)
        supportsHandoff = c.value("supports_handoff", or: false)
    }
}

struct HandoffResponse: Decodable, Equatable {
    let harness: String
    let threadID: String?
    let threadURL: String?
    let launched: Bool
    let prompt: String
    let launchCommand: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        harness = c.value("harness", or: "")
        threadID = c.text("thread_id")
        threadURL = c.text("thread_url")
        launched = c.value("launched", or: false)
        prompt = c.value("prompt", or: "")
        launchCommand = c.text("launch_command")
    }
}

enum AskEvent: Equatable {
    case sources(hits: [SearchHit], harness: String)
    case delta(String)
    case done(fullText: String)
    case failed(message: String, authRequired: Bool, loginCommand: String?)
}

struct AskEventWire: Decodable {
    let event: AskEvent?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        switch c.value("type", or: "") {
        case "sources": event = .sources(hits: c.value("hits", or: []), harness: c.value("harness", or: ""))
        case "delta": event = .delta(c.value("text", or: ""))
        case "done": event = .done(fullText: c.value("full_text", or: ""))
        case "error": event = .failed(message: c.value("message", or: "Ask failed."), authRequired: c.value("auth_required", or: false), loginCommand: c.text("login_command"))
        default: event = nil
        }
    }
}

struct ProfileResponse: Decodable, Equatable {
    let exists: Bool
    let path: String
    let updatedAt: String?
    let content: String
    let charCount: Int
    let wordCount: Int
    let interviewPromptVersion: String
    let interviewPrompt: String
    let harnessSnippet: String
    let template: String
    let loadError: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        exists = c.value("exists", or: false)
        path = c.value("path", or: "")
        updatedAt = c.text("updated_at")
        content = c.value("content", or: "")
        charCount = c.value("char_count", or: 0)
        wordCount = c.value("word_count", or: 0)
        interviewPromptVersion = c.value("interview_prompt_version", or: "v1")
        interviewPrompt = c.value("interview_prompt", or: "")
        harnessSnippet = c.value("harness_snippet", or: "")
        template = c.value("template", or: "")
        loadError = c.text("load_error")
    }
}

/// The hand-off targets the app offers directly, mapped to daemon bridge ids.
enum HandoffTarget: String, CaseIterable, Identifiable {
    case claudeCode = "claude"
    case codex = "codex"
    case opencode = "opencode"
    case t3Code = "t3-code"

    var id: String { rawValue }

    var name: String {
        switch self {
        case .claudeCode: "Claude Code"
        case .codex: "Codex"
        case .opencode: "OpenCode"
        case .t3Code: "T3 Code"
        }
    }

    static func named(_ bridgeID: String) -> String {
        if let known = HandoffTarget(rawValue: bridgeID) { return known.name }
        switch bridgeID {
        case "claude-agent-acp": return "Claude Code (ACP)"
        case "codex-acp": return "Codex (ACP)"
        case "antigravity-acp": return "Antigravity (ACP)"
        default: return Format.titleCase(slug: bridgeID)
        }
    }
}

/// The Library's tabs. The daemon has six capture types; the design groups them into four kinds.
enum LibraryKind: String, CaseIterable, Identifiable {
    case all, articles, videos, images, notes

    var id: String { rawValue }

    var title: String {
        switch self {
        case .all: "All"
        case .articles: "Articles"
        case .videos: "Videos"
        case .images: "Images"
        case .notes: "Notes"
        }
    }

    var singular: String {
        switch self {
        case .all: "Item"
        case .articles: "Article"
        case .videos: "Video"
        case .images: "Image"
        case .notes: "Note"
        }
    }

    /// Daemon `type` values in this tab.
    var types: [String] {
        switch self {
        case .all: []
        case .articles: ["article", "link", "tweet"]
        case .videos: ["video"]
        case .images: ["screenshot"]
        case .notes: ["note"]
        }
    }

    var icon: Icon {
        switch self {
        case .all: .library
        case .articles: .article
        case .videos: .video
        case .images: .image
        case .notes: .note
        }
    }

    init(type: String) {
        switch CaptureKind(raw: type) {
        case .video: self = .videos
        case .screenshot: self = .images
        case .note: self = .notes
        default: self = .articles
        }
    }
}

struct SyncRegisterResponse: Decodable {
    let vaultID: String
    let synced: Bool
    let warning: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        vaultID = c.value("vault_id", or: "")
        synced = c.value("synced", or: false)
        warning = c.text("warning")
    }
}

// MARK: - Quick Capture filing guess

/// `POST /api/classify/preview`: where the capture being typed would land. Nothing is saved.
struct ClassifyPreviewResponse: Decodable, Equatable {
    let space: String
    let spaceName: String
    let confidence: Double
    /// An existing group of `space` the text names ("storytelling/hooks").
    let group: String?
    let tags: [String]
    let reason: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        let space = c.value("space", or: "inbox")
        self.space = space
        spaceName = c.text("space_name") ?? Format.titleCase(slug: space)
        confidence = c.value("confidence", or: 0)
        group = c.text("group")
        tags = c.value("tags", or: [])
        reason = c.text("reason")
    }
}

// MARK: - Settings

/// `GET /api/config/settings`. Holds no tokens or keys.
struct SettingsResponse: Decodable, Equatable {
    let decisions: DecisionsSettings
    /// The engine filing saves right now: "local", "gemini-decisions", "jev" or "custom".
    let activeDecisionsProvider: String
    let agentBridge: AgentBridgeSettings
    let sync: SyncSettingsSummary

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        decisions = try c.decode(DecisionsSettings.self, forKey: AnyKey("decisions"))
        activeDecisionsProvider = c.value("active_decisions_provider", or: "local")
        agentBridge = try c.decode(AgentBridgeSettings.self, forKey: AnyKey("agent_bridge"))
        sync = try c.decode(SyncSettingsSummary.self, forKey: AnyKey("sync"))
    }
}

struct DecisionsSettings: Decodable, Equatable {
    /// "auto", "local", "gemini-decisions", "jev" or "custom".
    let provider: String
    /// Shown without credentials or query.
    let endpoint: String?
    let model: String?
    /// The name of the environment variable holding the key, never the key.
    let apiKeyEnv: String?
    let confidenceThreshold: Double
    let linkThreshold: Double

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        provider = c.text("provider") ?? "auto"
        endpoint = c.text("endpoint")
        model = c.text("model")
        apiKeyEnv = c.text("api_key_env")
        confidenceThreshold = c.value("confidence_threshold", or: 0.7)
        linkThreshold = c.value("link_threshold", or: 0.8)
    }
}

struct AgentBridgeSettings: Decodable, Equatable {
    /// Bridge id Ask uses when none is named: "claude", "codex", "t3-code".
    let defaultHarness: String?
    let t3CodeMcpURL: String?
    let askTimeoutSecs: Int
    let probeTimeoutSecs: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        defaultHarness = c.text("default_harness")
        t3CodeMcpURL = c.text("t3_code_mcp_url")
        askTimeoutSecs = c.int("ask_timeout_secs") ?? 120
        probeTimeoutSecs = c.int("probe_timeout_secs") ?? 5
    }
}

struct SyncSettingsSummary: Decodable, Equatable {
    let enabled: Bool
    let serverURL: String?
    let vaultID: String?
    /// The sync token lives in the macOS Keychain, not `engram.toml`.
    let tokenInKeychain: Bool

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        enabled = c.value("enabled", or: false)
        serverURL = c.text("server_url")
        vaultID = c.text("vault_id")
        tokenInKeychain = c.value("token_in_keychain", or: false)
    }
}

/// `PATCH /api/config/decisions`. Encoded with `.convertToSnakeCase`; nil fields stay as they
/// are and an empty string clears an optional one.
struct DecisionsPatch: Encodable {
    var provider: String?
    var endpoint: String?
    var model: String?
    var apiKeyEnv: String?
}

// MARK: - Activity and auto-grouping

/// One row of `GET /api/activity`: local opens and agent reads of a capture.
struct ActivityRow: Decodable, Equatable, Identifiable {
    var id: String { captureID }
    let captureID: String
    let accessCount: Int
    let agentReads: Int
    let lastAccessedAt: String?
    let lastAgent: String?
    /// Per-agent read counts (`agent_name -> reads`).
    let agentCounts: [String: Int]

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        captureID = c.value("capture_id", or: "")
        accessCount = c.int("access_count") ?? 0
        agentReads = c.int("agent_reads") ?? 0
        lastAccessedAt = c.text("last_accessed_at")
        lastAgent = c.text("last_agent")
        agentCounts = c.value("agent_counts", or: [:])
    }
}

/// `POST /api/spaces/{slug}/auto-group`.
struct AutoGroupResponse: Decodable, Equatable {
    struct Created: Decodable, Equatable {
        let group: String
        let captureIDs: [String]
        let namedBy: String

        init(from decoder: Decoder) throws {
            let c = try decoder.fields()
            group = c.value("group", or: "")
            captureIDs = c.value("capture_ids", or: [])
            namedBy = c.value("named_by", or: "local")
        }
    }

    let space: String
    let dryRun: Bool
    let groupsCreated: [Created]
    let capturesAssigned: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.fields()
        space = c.value("space", or: "")
        dryRun = c.value("dry_run", or: false)
        groupsCreated = c.value("groups_created", or: [])
        capturesAssigned = c.int("captures_assigned") ?? 0
    }
}
