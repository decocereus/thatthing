import Foundation

// Types for the routes the Graphite Quiet screens use: links, hand-offs, the brain graph,
// related captures, Ask (SSE), and the agent bridge. All keys are snake_case on the wire.

struct CaptureLink: Decodable, Equatable, Hashable {
    @Default<Defaults.EmptyString> var target: String
    /// "auto", "agent" or "user".
    @NonBlankDefault<Defaults.UserSource> var source: String
    @Default<Defaults.OneDouble> var weight: Double
}

struct CaptureHandoff: Decodable, Equatable, Hashable {
    @Default<Defaults.EmptyString> var harness: String
    @NonBlank var threadID: String?
    @NonBlank var threadURL: String?
    @Default<Defaults.EmptyString> var startedAt: String

    enum CodingKeys: String, CodingKey {
        case harness
        case threadID = "thread_id"
        case threadURL = "thread_url"
        case startedAt = "started_at"
    }
}

struct RelatedHit: Decodable, Identifiable, Equatable {
    var id: String { hit.id }
    let hit: SearchHit
    @LossyOptional var similarity: Double?
    @LossyOptional var explicitLink: CaptureLink?

    enum CodingKeys: String, CodingKey {
        case hit, similarity
        case explicitLink = "explicit_link"
    }
}

struct AccessReport: Decodable, Equatable {
    @Default<Defaults.EmptyString> var id: String
    @LossyInt var accessCount: Int
    @LossyInt var agentReads: Int

    enum CodingKeys: String, CodingKey {
        case id
        case accessCount = "access_count"
        case agentReads = "agent_reads"
    }
}

// MARK: - Brain

struct BrainGraph: Decodable, Equatable {
    @Default<Defaults.BrainRoot> var root: String
    @Default<Defaults.EmptyArray<BrainCrumb>> var breadcrumbs: [BrainCrumb]
    @LossyInt var totalCaptures: Int
    @Default<Defaults.EmptyArray<BrainNode>> var nodes: [BrainNode]
    @Default<Defaults.EmptyArray<BrainEdge>> var edges: [BrainEdge]
    @Default<Defaults.EmptyArray<CrossAreaAnchor>> var crossAreaAnchors: [CrossAreaAnchor]

    enum CodingKeys: String, CodingKey {
        case root, breadcrumbs
        case totalCaptures = "total_captures"
        case nodes, edges
        case crossAreaAnchors = "cross_area_anchors"
    }
}

struct BrainCrumb: Decodable, Equatable, Hashable {
    @Default<Defaults.EmptyString> var root: String
    @Default<Defaults.EmptyString> var label: String
}

struct BrainNode: Decodable, Equatable, Identifiable {
    @NonBlankDefault<Defaults.UUIDFallback> var id: String
    /// "space", "group" or "capture".
    @Default<Defaults.CaptureKindNode> var kind: String
    @Default<Defaults.EmptyString> var label: String
    @Default<Defaults.InboxSpace> var space: String
    @NonBlank var group: String?
    @NonBlank var captureType: String?
    @Default<Defaults.ZeroDouble> var x: Double
    @Default<Defaults.ZeroDouble> var y: Double
    @Default<Defaults.ZeroDouble> var z: Double
    @Default<Defaults.ZeroDouble> var maturity: Double
    @LossyInt var itemCount: Int
    @LossyInt var accessCount: Int
    @LossyInt var agentReads: Int
    @LossyInt var linkCount: Int
    @Default<Defaults.False> var hasChildren: Bool
    /// Distinct groups inside an area. Zero for groups and captures.
    @LossyInt var groupCount: Int
    @NonBlank var summary: String?
    @NonBlank var intent: String?

    var isCapture: Bool { kind == "capture" }

    enum CodingKeys: String, CodingKey {
        case id, kind, label, space, group
        case captureType = "capture_type"
        case x, y, z, maturity
        case itemCount = "item_count"
        case accessCount = "access_count"
        case agentReads = "agent_reads"
        case linkCount = "link_count"
        case hasChildren = "has_children"
        case groupCount = "group_count"
        case summary, intent
    }
}

struct BrainEdge: Decodable, Equatable, Hashable {
    @Default<Defaults.EmptyString> var source: String
    @Default<Defaults.EmptyString> var target: String
    @Default<Defaults.OneDouble> var weight: Double
}

struct CrossAreaAnchor: Decodable, Equatable, Hashable {
    @Default<Defaults.EmptyString> var space: String
    @Default<Defaults.EmptyString> var label: String
    @Default<Defaults.ZeroDouble> var x: Double
    @Default<Defaults.ZeroDouble> var y: Double
    @Default<Defaults.ZeroDouble> var z: Double
}

// MARK: - Agent bridge

/// One harness Engram can ask through or hand off to. Ids here are bridge ids
/// (`claude`, `codex`, `opencode`, `t3-code`), not MCP harness ids (`claude-code`).
struct HarnessStatus: Decodable, Equatable, Identifiable {
    @Default<Defaults.EmptyString> var id: String
    @Default<Defaults.EmptyString> var name: String
    @Default<Defaults.False> var installed: Bool
    @NonBlank var version: String?
    @Default<Defaults.UnknownAuth> var authState: String
    @NonBlank var authDetail: String?
    @NonBlank var loginCommand: String?
    @Default<Defaults.False> var supportsHandoff: Bool

    enum CodingKeys: String, CodingKey {
        case id, name, installed, version
        case authState = "auth_state"
        case authDetail = "auth_detail"
        case loginCommand = "login_command"
        case supportsHandoff = "supports_handoff"
    }
}

struct HandoffResponse: Decodable, Equatable {
    @Default<Defaults.EmptyString> var harness: String
    @NonBlank var threadID: String?
    @NonBlank var threadURL: String?
    @Default<Defaults.False> var launched: Bool
    @Default<Defaults.EmptyString> var prompt: String
    @NonBlank var launchCommand: String?

    enum CodingKeys: String, CodingKey {
        case harness
        case threadID = "thread_id"
        case threadURL = "thread_url"
        case launched, prompt
        case launchCommand = "launch_command"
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

    private enum CodingKeys: String, CodingKey {
        case type, hits, harness, text
        case fullText = "full_text"
        case message
        case authRequired = "auth_required"
        case loginCommand = "login_command"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = (try? c.decodeIfPresent(String.self, forKey: .type)) ?? ""
        switch type {
        case "sources":
            let hits = (try? c.decodeIfPresent([SearchHit].self, forKey: .hits)) ?? []
            let harness = (try? c.decodeIfPresent(String.self, forKey: .harness)) ?? ""
            event = .sources(hits: hits, harness: harness)
        case "delta":
            let text = (try? c.decodeIfPresent(String.self, forKey: .text)) ?? ""
            event = .delta(text)
        case "done":
            let fullText = (try? c.decodeIfPresent(String.self, forKey: .fullText)) ?? ""
            event = .done(fullText: fullText)
        case "error":
            let message = (try? c.decodeIfPresent(String.self, forKey: .message)) ?? "Ask failed."
            let authRequired = (try? c.decodeIfPresent(Bool.self, forKey: .authRequired)) ?? false
            let loginCommand = (try? c.decode(NonBlank.self, forKey: .loginCommand))?.wrappedValue
            event = .failed(message: message, authRequired: authRequired, loginCommand: loginCommand)
        default:
            event = nil
        }
    }
}

struct ProfileResponse: Decodable, Equatable {
    @Default<Defaults.False> var exists: Bool
    @Default<Defaults.EmptyString> var path: String
    @NonBlank var updatedAt: String?
    @Default<Defaults.EmptyString> var content: String
    @LossyInt var charCount: Int
    @LossyInt var wordCount: Int
    @Default<Defaults.PromptV1> var interviewPromptVersion: String
    @Default<Defaults.EmptyString> var interviewPrompt: String
    @Default<Defaults.EmptyString> var harnessSnippet: String
    @Default<Defaults.EmptyString> var template: String
    @NonBlank var loadError: String?

    enum CodingKeys: String, CodingKey {
        case exists, path
        case updatedAt = "updated_at"
        case content
        case charCount = "char_count"
        case wordCount = "word_count"
        case interviewPromptVersion = "interview_prompt_version"
        case interviewPrompt = "interview_prompt"
        case harnessSnippet = "harness_snippet"
        case template
        case loadError = "load_error"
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

struct SyncRegisterResponse: Decodable, Equatable {
    @Default<Defaults.EmptyString> var vaultID: String
    @NonBlank var warning: String?

    enum CodingKeys: String, CodingKey {
        case vaultID = "vault_id"
        case warning
    }
}

// MARK: - Quick Capture filing guess

/// `POST /api/v1/classify/preview`: where the capture being typed would land. Nothing is saved.
struct ClassifyPreviewResponse: Decodable, Equatable {
    @Default<Defaults.InboxSpace> var space: String
    @NonBlank private var rawSpaceName: String?
    @Default<Defaults.ZeroDouble> var confidence: Double
    /// An existing group of `space` the text names ("storytelling/hooks").
    @NonBlank var group: String?
    @Default<Defaults.EmptyArray<String>> var tags: [String]

    var spaceName: String { rawSpaceName ?? Format.titleCase(slug: space) }

    enum CodingKeys: String, CodingKey {
        case space
        case rawSpaceName = "space_name"
        case confidence, group, tags
    }
}

// MARK: - Settings

/// `GET /api/v1/config/settings`. Holds no tokens or keys.
struct SettingsResponse: Decodable, Equatable {
    let decisions: DecisionsSettings
    /// The engine filing saves right now: "local", "gemini-decisions", "jev" or "custom".
    @Default<Defaults.LocalProvider> var activeDecisionsProvider: String
    let agentBridge: AgentBridgeSettings
    let sync: SyncSettingsSummary
    @Default<Defaults.DefaultVideoTranscription> var videoTranscription: VideoTranscriptionSettings
    @Default<Defaults.DefaultVideoTranscriptionStatus> var videoTranscriptionStatus: VideoTranscriptionStatus

    enum CodingKeys: String, CodingKey {
        case decisions
        case activeDecisionsProvider = "active_decisions_provider"
        case agentBridge = "agent_bridge"
        case sync
        case videoTranscription = "video_transcription"
        case videoTranscriptionStatus = "video_transcription_status"
    }
}

struct VideoTranscriptionSettings: Decodable, Equatable {
    @Default<Defaults.False> var enabled: Bool
    /// "auto", "cohere-mlx", or "whisper-cli".
    @NonBlankDefault<Defaults.AutoProvider> var provider: String
    @NonBlank var modelPath: String?

    enum CodingKeys: String, CodingKey {
        case enabled, provider
        case modelPath = "model_path"
    }
}

struct DetectedAsrModel: Decodable, Equatable, Identifiable {
    var id: String { "\(engine):\(path)" }
    @Default<Defaults.EmptyString> var engine: String
    @Default<Defaults.EmptyString> var name: String
    @Default<Defaults.EmptyString> var path: String
    @Default<Defaults.EmptyString> var source: String
    @LossyInt var sizeBytes: Int
    @Default<Defaults.False> var runtimeReady: Bool

    var formattedSize: String {
        let gb = Double(sizeBytes) / 1_000_000_000.0
        if gb >= 1.0 {
            return String(format: "%.1f GB", gb)
        }
        let mb = max(1, Int((Double(sizeBytes) / 1_000_000.0).rounded()))
        return "\(mb) MB"
    }

    enum CodingKeys: String, CodingKey {
        case engine, name, path, source
        case sizeBytes = "size_bytes"
        case runtimeReady = "runtime_ready"
    }
}

struct VideoModelDownloadState: Decodable, Equatable {
    /// "idle", "downloading", "done", or "failed".
    @NonBlankDefault<Defaults.IdleStatus> var status: String
    @NonBlank var stage: String?
    @NonBlank var error: String?
}

struct VideoTranscriptionStatus: Decodable, Equatable {
    @Default<Defaults.False> var appleSilicon: Bool
    @Default<Defaults.EmptyArray<DetectedAsrModel>> var detectedModels: [DetectedAsrModel]
    @NonBlank var activeEngine: String?
    @Default<Defaults.False> var ready: Bool
    @Default<Defaults.False> var cohereModelPresent: Bool
    @Default<Defaults.False> var cohereRuntimeReady: Bool
    @NonBlankDefault<Defaults.CohereModelID> var cohereModelID: String
    @Default<Defaults.CohereDownloadGB> var cohereDownloadSizeGB: Double
    @Default<Defaults.EmptyArray<String>> var missingTools: [String]
    @Default<Defaults.DefaultVideoModelDownload> var download: VideoModelDownloadState

    var activeReadyModel: DetectedAsrModel? {
        if let activeEngine {
            return detectedModels.first { $0.engine == activeEngine && $0.runtimeReady }
        }
        return detectedModels.first { $0.runtimeReady }
    }

    enum CodingKeys: String, CodingKey {
        case appleSilicon = "apple_silicon"
        case detectedModels = "detected_models"
        case activeEngine = "active_engine"
        case ready
        case cohereModelPresent = "cohere_model_present"
        case cohereRuntimeReady = "cohere_runtime_ready"
        case cohereModelID = "cohere_model_id"
        case cohereDownloadSizeGB = "cohere_download_size_gb"
        case missingTools = "missing_tools"
        case download
    }
}

/// `PATCH /api/v1/config/video-transcription`.
struct VideoTranscriptionPatch: Encodable {
    var enabled: Bool?
    var provider: String?
    var modelPath: String?
}

struct DecisionsSettings: Decodable, Equatable {
    /// "auto", "local", "gemini-decisions", "jev" or "custom".
    @NonBlankDefault<Defaults.AutoProvider> var provider: String
    /// Shown without credentials or query.
    @NonBlank var endpoint: String?
    @NonBlank var model: String?
    /// The name of the environment variable holding the key, never the key.
    @NonBlank var apiKeyEnv: String?
    @Default<Defaults.LinkThreshold> var linkThreshold: Double

    enum CodingKeys: String, CodingKey {
        case provider, endpoint, model
        case apiKeyEnv = "api_key_env"
        case linkThreshold = "link_threshold"
    }
}

struct AgentBridgeSettings: Decodable, Equatable {
    /// Bridge id Ask uses when none is named: "claude", "codex", "t3-code".
    @NonBlank var defaultHarness: String?
    @NonBlank var t3CodeMcpURL: String?

    enum CodingKeys: String, CodingKey {
        case defaultHarness = "default_harness"
        case t3CodeMcpURL = "t3_code_mcp_url"
    }
}

struct SyncSettingsSummary: Decodable, Equatable {
    @Default<Defaults.False> var enabled: Bool
    @NonBlank var serverURL: String?
    @NonBlank var vaultID: String?
    /// The sync token lives in the macOS Keychain, not `engram.toml`.
    @Default<Defaults.False> var tokenInKeychain: Bool

    enum CodingKeys: String, CodingKey {
        case enabled
        case serverURL = "server_url"
        case vaultID = "vault_id"
        case tokenInKeychain = "token_in_keychain"
    }
}

/// `PATCH /api/v1/config/decisions`. Encoded with `.convertToSnakeCase`; nil fields stay as they
/// are and an empty string clears an optional one.
struct DecisionsPatch: Encodable {
    var provider: String?
    var endpoint: String?
    var model: String?
    var apiKeyEnv: String?
}

// MARK: - Activity and auto-grouping

/// One row of `GET /api/v1/activity`: local opens and agent reads of a capture.
struct ActivityRow: Decodable, Equatable, Identifiable {
    var id: String { captureID }
    @Default<Defaults.EmptyString> var captureID: String
    @LossyInt var accessCount: Int
    @LossyInt var agentReads: Int
    @NonBlank var lastAgent: String?
    /// Per-agent read counts (`agent_name -> reads`).
    @Default<Defaults.EmptyDict<String, Int>> var agentCounts: [String: Int]

    enum CodingKeys: String, CodingKey {
        case captureID = "capture_id"
        case accessCount = "access_count"
        case agentReads = "agent_reads"
        case lastAgent = "last_agent"
        case agentCounts = "agent_counts"
    }
}

/// `POST /api/v1/spaces/{slug}/auto-group`.
struct AutoGroupResponse: Decodable, Equatable {
    struct Created: Decodable, Equatable {
        @Default<Defaults.EmptyString> var group: String
        @Default<Defaults.EmptyArray<String>> var captureIDs: [String]

        enum CodingKeys: String, CodingKey {
            case group
            case captureIDs = "capture_ids"
        }
    }

    @Default<Defaults.EmptyString> var space: String
    @Default<Defaults.False> var dryRun: Bool
    @Default<Defaults.EmptyArray<Created>> var groupsCreated: [Created]
    @LossyInt var capturesAssigned: Int

    enum CodingKeys: String, CodingKey {
        case space
        case dryRun = "dry_run"
        case groupsCreated = "groups_created"
        case capturesAssigned = "captures_assigned"
    }
}
