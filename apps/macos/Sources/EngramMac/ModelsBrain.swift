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

/// The hand-off targets the design names, mapped to bridge ids.
enum HandoffTarget: String, CaseIterable, Identifiable {
    case claudeCode = "claude"
    case codex = "codex"
    case t3Code = "t3-code"

    var id: String { rawValue }

    var name: String {
        switch self {
        case .claudeCode: "Claude Code"
        case .codex: "Codex"
        case .t3Code: "T3 Code"
        }
    }

    static func named(_ bridgeID: String) -> String {
        HandoffTarget(rawValue: bridgeID)?.name ?? Format.titleCase(slug: bridgeID)
    }
}

/// The Library's tabs. The daemon has six capture types; the design groups them into five kinds.
enum LibraryKind: String, CaseIterable, Identifiable {
    case all, articles, videos, images, notes, voice

    var id: String { rawValue }

    var title: String {
        switch self {
        case .all: "All"
        case .articles: "Articles"
        case .videos: "Videos"
        case .images: "Images"
        case .notes: "Notes"
        case .voice: "Voice"
        }
    }

    var singular: String {
        switch self {
        case .all: "Item"
        case .articles: "Article"
        case .videos: "Video"
        case .images: "Image"
        case .notes: "Note"
        case .voice: "Voice note"
        }
    }

    /// Daemon `type` values in this tab. Voice has none yet (backend gap).
    var types: [String] {
        switch self {
        case .all: []
        case .articles: ["article", "link", "tweet"]
        case .videos: ["video"]
        case .images: ["screenshot"]
        case .notes: ["note"]
        case .voice: []
        }
    }

    var icon: Icon {
        switch self {
        case .all: .library
        case .articles: .article
        case .videos: .video
        case .images: .image
        case .notes: .note
        case .voice: .voice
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
