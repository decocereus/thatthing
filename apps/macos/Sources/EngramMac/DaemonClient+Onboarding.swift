import Foundation

extension DaemonClient {
    func fetchRulesStatus() async throws -> RulesStatus {
        try await get("api/v1/agents/rules")
    }

    /// An empty list asks the daemon for every detected app with a writable rules file.
    func installRules(harnesses: [String]) async throws -> RulesStatus {
        try decode(await send("POST", "api/v1/agents/rules/install", body: ["harnesses": harnesses]))
    }

    func installSessionHook() async throws -> HookStatus {
        try decode(await send("POST", "api/v1/agents/hook/install"))
    }

    func fetchProfileSources() async throws -> ProfileSourcesResponse {
        try await get("api/v1/profile/sources")
    }

    /// Never writes the profile. An agent draft can take about a minute.
    func draftProfile(sources: [String], harness: String? = nil) async throws -> ProfileDraftResponse {
        struct Body: Encodable {
            let sources: [String]
            let harness: String?
        }
        return try decode(await send("POST", "api/v1/profile/draft", body: Body(sources: sources, harness: harness), timeout: 90))
    }

    func fetchProjectSuggestions() async throws -> ProjectSuggestionsResponse {
        try await get("api/v1/projects/suggestions")
    }

    /// Projects already set up: spaces with a `project/<slug>/plan` note.
    func fetchProjects() async throws -> CreateProjectsResponse {
        try await get("api/v1/projects")
    }

    func createProjects(_ projects: [ProjectInput]) async throws -> CreateProjectsResponse {
        struct Body: Encodable { let projects: [ProjectInput] }
        let response: CreateProjectsResponse = try decode(
            await send("POST", "api/v1/projects", body: Body(projects: projects), timeout: 60))
        await didMutate()
        return response
    }

    func fetchImportSources() async throws -> ImportSourcesResponse {
        try await get("api/v1/import/sources", timeout: 20)
    }

    func startImport(sources: [String], folder: String?) async throws -> ImportJob {
        struct Body: Encodable {
            let sources: [String]
            let folder: String?
        }
        return try decode(await send("POST", "api/v1/import", body: Body(sources: sources, folder: folder)))
    }

    func fetchImportJob(id: String) async throws -> ImportJob {
        try await get("api/v1/import/\(Self.pathSegment(id))")
    }

    func applyImportGroups(_ groups: [ImportGroupChoice]) async throws -> ApplyImportGroupsResponse {
        struct Body: Encodable { let groups: [ImportGroupChoice] }
        let response: ApplyImportGroupsResponse = try decode(await send("POST", "api/v1/import/groups", body: Body(groups: groups)))
        await didMutate()
        return response
    }

    func fetchAgentActivity(since: Date, limit: Int = 50) async throws -> AgentActivityResponse {
        try await get(
            "api/v1/agents/activity",
            query: [
                URLQueryItem(name: "since", value: Self.rfc3339(since)),
                URLQueryItem(name: "limit", value: String(limit)),
            ],
            timeout: 10)
    }

    static func rfc3339(_ date: Date) -> String {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        return formatter.string(from: date)
    }
}
