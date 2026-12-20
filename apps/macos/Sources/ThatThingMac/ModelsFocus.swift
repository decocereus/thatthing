import Foundation

struct CommitmentStatus: Decodable, Equatable, Identifiable {
    let id: String
    let label: String
    let dailyTarget: Int
    let dailyCeiling: Int
    let state: String
    let count: Int
    let updatedAtMs: Int64?

    enum CodingKeys: String, CodingKey {
        case id, label, state, count
        case dailyTarget = "daily_target"
        case dailyCeiling = "daily_ceiling"
        case updatedAtMs = "updated_at_ms"
    }

    var isCompleted: Bool {
        state == "completed" && count >= max(1, dailyTarget)
    }

    var shortStatus: String {
        switch state {
        case "completed": return "\(count)/\(dailyTarget) done"
        case "confirmed_zero": return "Pending (0/\(dailyTarget))"
        default: return "Unconfirmed"
        }
    }
}

struct FocusPass: Decodable, Equatable, Identifiable {
    let id: String
    let scope: String
    let target: String?
    let reason: String?
    let createdAtMs: Int64
    let expiresAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case id, scope, target, reason
        case createdAtMs = "created_at_ms"
        case expiresAtMs = "expires_at_ms"
    }

    var remainingMinutes: Int {
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        return max(0, Int((expiresAtMs - nowMs) / 60_000))
    }
}

struct FocusHookTargetStatus: Decodable, Equatable, Identifiable {
    let harness: String
    let displayName: String
    let detected: Bool
    let installed: Bool
    let settingsFile: String
    let command: String
    let error: String?

    var id: String { harness }

    enum CodingKeys: String, CodingKey {
        case harness, detected, installed, command, error
        case displayName = "display_name"
        case settingsFile = "settings_file"
    }
}

struct FocusStatusResponse: Decodable, Equatable {
    let configured: Bool
    let syncEnabled: Bool?
    let mode: String
    let delivery: String
    let dayKey: String
    let commitments: [CommitmentStatus]
    let activePasses: [FocusPass]
    let interventionsToday: Int
    let maxInterventionsPerDay: Int
    let decisionsProvider: String
    let hooks: [FocusHookTargetStatus]

    enum CodingKeys: String, CodingKey {
        case configured, mode, delivery, commitments, hooks
        case syncEnabled = "sync_enabled"
        case dayKey = "day_key"
        case activePasses = "active_passes"
        case interventionsToday = "interventions_today"
        case maxInterventionsPerDay = "max_interventions_per_day"
        case decisionsProvider = "decisions_provider"
    }

    var primaryCommitment: CommitmentStatus? { commitments.first }
}

struct FocusTurnDiagnostic: Decodable, Equatable, Identifiable {
    let eventId: String
    let deviceName: String?
    let harness: String
    let sessionId: String
    let actor: String
    let canonicalRepoId: String?
    let decision: String
    let observedAtMs: Int64

    var id: String { eventId }

    enum CodingKeys: String, CodingKey {
        case harness, actor, decision
        case eventId = "event_id"
        case deviceName = "device_name"
        case sessionId = "session_id"
        case canonicalRepoId = "canonical_repo_id"
        case observedAtMs = "observed_at_ms"
    }
}

struct FocusInterventionDiagnostic: Decodable, Equatable, Identifiable {
    let id: String
    let dayKey: String
    let harness: String
    let sessionId: String
    let canonicalRepoId: String?
    let loopLabel: String?
    let delivery: String
    let status: String
    let reason: String
    let createdAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case id, harness, delivery, status, reason
        case dayKey = "day_key"
        case sessionId = "session_id"
        case canonicalRepoId = "canonical_repo_id"
        case loopLabel = "loop_label"
        case createdAtMs = "created_at_ms"
    }
}

struct FocusDecisionEvalDiagnostic: Decodable, Equatable, Identifiable {
    let id: String
    let dayKey: String
    let sessionId: String
    let canonicalRepoId: String?
    let provider: String
    let activityIntent: String?
    let pAdvancing: Double?
    let pRefuge: Double?
    let pStalling: Double?
    let pException: Double?
    let nudgeScore: Double?
    let nudgeConfidence: Double?
    let wouldNudge: Bool
    let createdAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case id, provider
        case dayKey = "day_key"
        case sessionId = "session_id"
        case canonicalRepoId = "canonical_repo_id"
        case activityIntent = "activity_intent"
        case pAdvancing = "p_advancing"
        case pRefuge = "p_refuge"
        case pStalling = "p_stalling"
        case pException = "p_exception"
        case nudgeScore = "nudge_score"
        case nudgeConfidence = "nudge_confidence"
        case wouldNudge = "would_nudge"
        case createdAtMs = "created_at_ms"
    }
}

struct FocusDiagnosticsResponse: Decodable, Equatable {
    let dayKey: String
    let mode: String
    let recentTurns: [FocusTurnDiagnostic]
    let recentInterventions: [FocusInterventionDiagnostic]
    let recentDecisionEvals: [FocusDecisionEvalDiagnostic]

    enum CodingKeys: String, CodingKey {
        case mode
        case dayKey = "day_key"
        case recentTurns = "recent_turns"
        case recentInterventions = "recent_interventions"
        case recentDecisionEvals = "recent_decision_evals"
    }
}
