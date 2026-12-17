import Foundation

// Wire shapes for first-run setup. Mirrors crates/protocol/src/onboarding.rs (snake_case JSON).
// Every field decodes defensively so a missing or renamed key degrades a row instead of a step.

struct RulesTarget: Decodable, Equatable, Identifiable {
    var id: String { harness }
    @Default<Defaults.EmptyString> var harness: String
    @Default<Defaults.EmptyString> var displayName: String
    @Default<Defaults.False> var detected: Bool
    @NonBlank var file: String?
    @Default<Defaults.False> var installed: Bool
    @NonBlank var pasteInto: String?
    @NonBlank var error: String?

    enum CodingKeys: String, CodingKey {
        case harness
        case displayName = "display_name"
        case detected, file, installed
        case pasteInto = "paste_into"
        case error
    }
}

struct RulesStatus: Decodable, Equatable {
    @Default<Defaults.EmptyString> var text: String
    @Default<Defaults.EmptyString> var startMarker: String
    @Default<Defaults.EmptyString> var endMarker: String
    @Default<Defaults.EmptyArray<RulesTarget>> var targets: [RulesTarget]

    enum CodingKeys: String, CodingKey {
        case text
        case startMarker = "start_marker"
        case endMarker = "end_marker"
        case targets
    }

    /// Bullet lines in the block, for "Adds N lines".
    var ruleLineCount: Int {
        text.split(separator: "\n").filter { $0.hasPrefix("- ") }.count
    }
}

struct HookStatus: Decodable, Equatable {
    @Default<Defaults.False> var installed: Bool
    @Default<Defaults.EmptyString> var settingsFile: String
    @Default<Defaults.EmptyString> var command: String
    @NonBlank var error: String?

    enum CodingKeys: String, CodingKey {
        case installed
        case settingsFile = "settings_file"
        case command, error
    }
}

struct ProfileSource: Decodable, Equatable, Identifiable {
    @Default<Defaults.EmptyString> var id: String
    @Default<Defaults.EmptyString> var label: String
    @Default<Defaults.EmptyString> var detail: String
    @LossyInt var count: Int
    @Default<Defaults.False> var available: Bool
}

struct ProfileSourcesResponse: Decodable, Equatable {
    @Default<Defaults.EmptyArray<ProfileSource>> var sources: [ProfileSource]
}

struct ProfileDraftLine: Decodable, Equatable {
    @Default<Defaults.EmptyString> var text: String
    @Default<Defaults.EmptyString> var source: String
}

struct ProfileDraftSection: Decodable, Equatable {
    @Default<Defaults.EmptyString> var name: String
    @Default<Defaults.EmptyArray<ProfileDraftLine>> var lines: [ProfileDraftLine]
}

struct ProfileDraftResponse: Decodable, Equatable {
    @Default<Defaults.LocalProvider> var draftedBy: String
    @Default<Defaults.EmptyString> var draftedByName: String
    @Default<Defaults.EmptyArray<ProfileDraftSection>> var sections: [ProfileDraftSection]
    @Default<Defaults.EmptyString> var content: String
    @NonBlank var fallbackReason: String?

    enum CodingKeys: String, CodingKey {
        case draftedBy = "drafted_by"
        case draftedByName = "drafted_by_name"
        case sections, content
        case fallbackReason = "fallback_reason"
    }
}

struct ProjectSuggestion: Decodable, Equatable {
    @Default<Defaults.EmptyString> var name: String
    @Default<Defaults.EmptyString> var goal: String
    @Default<Defaults.EmptyString> var source: String
}

struct ProjectSuggestionsResponse: Decodable, Equatable {
    @Default<Defaults.EmptyArray<ProjectSuggestion>> var projects: [ProjectSuggestion]
}

struct ProjectInput: Encodable, Equatable {
    let name: String
    let goal: String
}

struct CreatedProject: Decodable, Equatable, Identifiable {
    var id: String { slug }
    @Default<Defaults.EmptyString> var name: String
    @Default<Defaults.EmptyString> var slug: String
    @Default<Defaults.EmptyString> var space: String
    @Default<Defaults.EmptyString> var planKey: String
    @Default<Defaults.EmptyString> var planCaptureID: String
    @Default<Defaults.False> var spaceCreated: Bool

    enum CodingKeys: String, CodingKey {
        case name, slug, space
        case planKey = "plan_key"
        case planCaptureID = "plan_capture_id"
        case spaceCreated = "space_created"
    }
}

struct CreateProjectsResponse: Decodable, Equatable {
    @Default<Defaults.EmptyArray<CreatedProject>> var created: [CreatedProject]
}

struct ImportSource: Decodable, Equatable, Identifiable {
    @Default<Defaults.EmptyString> var id: String
    @Default<Defaults.EmptyString> var label: String
    @Default<Defaults.False> var available: Bool
    @LossyInt var count: Int
    @Default<Defaults.EmptyString> var detail: String
    @NonBlank var needsAccess: String?

    enum CodingKeys: String, CodingKey {
        case id, label, available, count, detail
        case needsAccess = "needs_access"
    }
}

struct ImportSourcesResponse: Decodable, Equatable {
    @Default<Defaults.EmptyArray<ImportSource>> var sources: [ImportSource]
    @LossyInt var maxBatch: Int

    enum CodingKeys: String, CodingKey {
        case sources
        case maxBatch = "max_batch"
    }
}

struct ImportGroup: Decodable, Equatable, Identifiable {
    @Default<Defaults.UUIDFallback> var id: String
    @Default<Defaults.EmptyString> var label: String
    @Default<Defaults.EmptyArray<String>> var terms: [String]
    @LossyInt var count: Int
    @Default<Defaults.EmptyArray<String>> var examples: [String]
    @Default<Defaults.EmptyArray<String>> var captureIDs: [String]
    @Default<Defaults.EmptyArray<String>> var suggestions: [String]
    @Default<Defaults.InboxSpace> var suggestedSpace: String

    enum CodingKeys: String, CodingKey {
        case id, label, terms, count, examples
        case captureIDs = "capture_ids"
        case suggestions
        case suggestedSpace = "suggested_space"
    }
}

struct ImportResult: Decodable, Equatable {
    @LossyInt var imported: Int
    @LossyInt var skippedDuplicates: Int
    @LossyInt var found: Int
    @Default<Defaults.False> var capped: Bool
    @Default<Defaults.EmptyArray<ImportGroup>> var groups: [ImportGroup]
    @Default<Defaults.EmptyArray<String>> var ungroupedIDs: [String]
    @Default<Defaults.EmptyString> var groupedBy: String
    @LossyInt var enrichmentQueued: Int

    enum CodingKeys: String, CodingKey {
        case imported
        case skippedDuplicates = "skipped_duplicates"
        case found, capped, groups
        case ungroupedIDs = "ungrouped_ids"
        case groupedBy = "grouped_by"
        case enrichmentQueued = "enrichment_queued"
    }
}

struct ImportJob: Decodable, Equatable {
    enum State: String {
        case reading, saving, grouping, done, failed
    }

    @Default<Defaults.EmptyString> var id: String
    @Default<Defaults.EmptyString> private var rawState: String
    @LossyInt var done: Int
    @LossyInt var total: Int
    @LossyOptional var result: ImportResult?
    @NonBlank var error: String?

    var state: State { State(rawValue: rawState) ?? .reading }
    var finished: Bool { state == .done || state == .failed }

    enum CodingKeys: String, CodingKey {
        case id
        case rawState = "state"
        case done, total, result, error
    }
}

struct ImportGroupChoice: Encodable, Equatable {
    let captureIds: [String]
    let intent: String
    let space: String?
}

struct ApplyImportGroupsResponse: Decodable, Equatable {
    @LossyInt var updated: Int
}

struct AgentActivityCapture: Decodable, Equatable, Identifiable {
    @Default<Defaults.UUIDFallback> var id: String
    @Default<Defaults.EmptyString> var title: String
    @Default<Defaults.EmptyString> var intent: String
    @Default<Defaults.EmptyString> var space: String
}

struct AgentActivityItem: Decodable, Equatable {
    @Default<Defaults.EmptyString> var ts: String
    @Default<Defaults.EmptyString> var tool: String
    @Default<Defaults.EmptyString> var profile: String
    @Default<Defaults.EmptyString> var client: String
    @NonBlank var query: String?
    @NonBlank var project: String?
    @Default<Defaults.False> var allowed: Bool
    @Default<Defaults.EmptyArray<AgentActivityCapture>> var captures: [AgentActivityCapture]

    var isRecall: Bool { tool == "brain_recall" || tool == "brain_search" }
    var isProfileRead: Bool { tool == "brain_profile_get" }
}

struct AgentActivityResponse: Decodable, Equatable {
    @Default<Defaults.EmptyArray<AgentActivityItem>> var items: [AgentActivityItem]
}
