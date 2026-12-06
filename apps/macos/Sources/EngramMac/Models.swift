import Foundation

struct DaemonStatus: Codable {
    let version: String
    let vault_dir: String
    let device_id: String
    let device_name: String
    let capture_count: Int
    let space_counts: [SpaceCount]
    let sync: SyncStatusSummary
}

struct SyncStatusSummary: Codable {
    let enabled: Bool
    let server_url: String?
    let vault_id: String?
    let last_synced_rev: Int64
    let last_sync_at: String?
    let pending_changes: Int
    let conflicts: [String]
}

struct SpaceCount: Codable, Identifiable {
    var id: String { slug }
    let slug: String
    let name: String
    let description: String
    let count: Int
}

struct SearchHit: Codable, Identifiable {
    let id: String
    let type: String
    let title: String
    let author: String?
    let space: String
    let intent: String
    let tags: [String]
    let source_url: String?
    let captured_at: String
    let confidence: Double?
    let status: String?
    let score: Double
    let snippet: String
}

struct CaptureRequestPayload: Codable {
    let content: String
    let intent: String
    let title: String?
    let source_url: String?
    let space: String?
    let tags: [String]
}

struct CaptureFrontmatter: Codable {
    let id: String
    let type: String
    let title: String
    let source_url: String?
    let space: String
    let intent: String
    let tags: [String]
    let confidence: Double
}

struct CaptureItemResponse: Codable {
    let frontmatter: CaptureFrontmatter
    let body: String
    let rel_path: String
}

struct ScanReport: Codable {
    let scanned_at: String
    let harnesses: [HarnessReport]
    let detected_sources: [DetectedSourceMount]
    let shared_agents_skills_count: Int
    let drift: [DriftItem]
}

struct HarnessReport: Codable, Identifiable {
    var id: String { display_name }
    let display_name: String
    let detected: Bool
    let root_dir: String
    let rules: DiscoveredRules?
    let skills: [DiscoveredSkill]
    let mcps: [McpServerDef]
    let plugins: [String]
    let warnings: [String]
}

struct DiscoveredRules: Codable {
    let path: String
    let exists: Bool
    let size_bytes: UInt64?
}

struct DiscoveredSkill: Codable, Identifiable {
    var id: String { name }
    let name: String
    let path: String
    let source_root: String?
    let has_skill_md: Bool
}

struct McpServerDef: Codable, Identifiable {
    var id: String { name }
    let name: String
    let enabled: Bool
    let scrubbed_secrets: [String]
}

struct DetectedSourceMount: Codable, Identifiable {
    var id: String { path }
    let path: String
    let kind: String
    let skill_count: Int
}

struct DriftItem: Codable, Identifiable {
    var id: String { "\(category):\(name)" }
    let category: String
    let name: String
    let detail: String
}

struct SyncCycleReport: Codable {
    let pulled: Int
    let pushed: Int
    let conflicts: [String]
    let latest_rev: Int64
}
