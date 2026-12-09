import Foundation

/// Calls behind the Ask, Brain, Library card and agent screens.
extension DaemonClient {
    // MARK: - Brain

    /// `root` is "brain", "space:<slug>" or "group:<slug>/<path>".
    func fetchBrainGraph(root: String = "brain", maxPoints: Int = 1500) async throws -> BrainGraph {
        try await get(
            "api/v1/brain/graph",
            query: [
                URLQueryItem(name: "root", value: root),
                URLQueryItem(name: "max_points", value: String(maxPoints)),
            ])
    }

    /// Clusters an area's ungrouped saves into groups. `harness` names them; nil lets the daemon pick.
    func autoGroup(space slug: String, dryRun: Bool = false, harness: String? = nil) async throws -> AutoGroupResponse {
        struct Body: Encodable {
            let dryRun: Bool
            let harness: String?
        }
        let response: AutoGroupResponse = try decode(
            await send(
                "POST", "api/v1/spaces/\(Self.pathSegment(slug))/auto-group", body: Body(dryRun: dryRun, harness: harness), timeout: 120
            ))
        if !dryRun { await didMutate() }
        return response
    }

    // MARK: - Captures

    /// Where a capture being typed would land. Read-only; meant to run as the user types.
    func classifyPreview(
        content: String, intent: String, title: String?, sourceURL: String?, captureType: String?,
        ocrText: String? = nil
    ) async throws -> ClassifyPreviewResponse {
        struct Body: Encodable {
            let content: String
            let intent: String
            let title: String?
            let sourceUrl: String?
            let captureType: String?
            let ocrText: String?
        }
        return try decode(
            await send(
                "POST", "api/v1/classify/preview",
                body: Body(
                    content: content, intent: intent, title: title, sourceUrl: sourceURL,
                    captureType: captureType, ocrText: ocrText),
                timeout: 4
            ))
    }

    /// Local opens and agent reads, most recent first.
    func fetchActivity(captureID: String? = nil, agent: String? = nil, limit: Int = 100) async throws -> [ActivityRow] {
        try await fetchActivityPage(captureID: captureID, agent: agent, limit: limit, cursor: nil).items
    }

    /// Keyset-paginated activity feed (`X-Next-Cursor` header when more rows exist).
    func fetchActivityPage(
        captureID: String? = nil, agent: String? = nil, limit: Int = 100, cursor: String? = nil
    ) async throws -> (items: [ActivityRow], nextCursor: String?) {
        var query = [URLQueryItem(name: "limit", value: String(limit))]
        if let captureID { query.append(URLQueryItem(name: "capture_id", value: captureID)) }
        if let agent { query.append(URLQueryItem(name: "agent", value: agent)) }
        if let cursor, !cursor.isEmpty { query.append(URLQueryItem(name: "cursor", value: cursor)) }
        let (data, http) = try await performWithResponse("GET", "api/v1/activity", query: query, body: nil, timeout: 30)
        let rows: [ActivityRow] = try decode(data)
        let next = http.value(forHTTPHeaderField: "X-Next-Cursor")
        return (rows, next?.isEmpty == false ? next : nil)
    }

    func fetchRelated(id: String, limit: Int = 8) async throws -> [RelatedHit] {
        try await get("api/v1/captures/\(Self.pathSegment(id))/related", query: [URLQueryItem(name: "limit", value: String(limit))])
    }

    /// Counts one open from the app. Returns the access and agent-read totals.
    @discardableResult
    func recordAccess(id: String) async throws -> AccessReport {
        try decode(await send("POST", "api/v1/captures/\(Self.pathSegment(id))/access"))
    }

    func addLink(from id: String, to target: String) async throws {
        struct Body: Encodable {
            let target: String
            let source = "user"
        }
        _ = try await send("POST", "api/v1/captures/\(Self.pathSegment(id))/links", body: Body(target: target))
        await didMutate()
    }

    func removeLink(from id: String, to target: String) async throws {
        _ = try await send("DELETE", "api/v1/captures/\(Self.pathSegment(id))/links/\(Self.pathSegment(target))")
        await didMutate()
    }

    // MARK: - Agents

    func fetchHarnessStatus(recheck: Bool = false) async throws -> [HarnessStatus] {
        recheck
            ? try decode(await send("POST", "api/v1/harnesses/recheck"))
            : try await get("api/v1/harnesses/status")
    }

    /// Removes only Engram's MCP entry from one agent's config. The agent's other servers stay.
    func unregisterMcp(harness: String) async throws {
        _ = try await send("POST", "api/v1/harnesses/unregister-mcp", body: ["harness": harness])
        await fetchScan()
    }

    // MARK: - Settings

    func fetchSettings() async throws -> SettingsResponse {
        try await get("api/v1/config/settings", timeout: 10)
    }

    /// Saves the filing engine and switches the daemon to it. A bad value comes back as a 400.
    @discardableResult
    func patchDecisions(_ patch: DecisionsPatch) async throws -> SettingsResponse {
        let response: SettingsResponse = try decode(await send("PATCH", "api/v1/config/decisions", body: patch))
        await fetchStatus()
        return response
    }

    /// `defaultHarness` is a bridge id ("claude", "codex", "opencode", "t3-code"); an empty string clears it.
    @discardableResult
    func patchAgentBridge(defaultHarness: String) async throws -> SettingsResponse {
        try decode(await send("PATCH", "api/v1/config/agent-bridge", body: ["default_harness": defaultHarness]))
    }

    /// Sets or clears T3 Code's Streamable HTTP MCP URL (`""` clears it).
    @discardableResult
    func patchAgentBridge(t3CodeMcpURL: String) async throws -> SettingsResponse {
        try decode(await send("PATCH", "api/v1/config/agent-bridge", body: ["t3_code_mcp_url": t3CodeMcpURL]))
    }

    /// Saves opt-in local video transcription settings without downloading any model.
    @discardableResult
    func patchVideoTranscription(_ patch: VideoTranscriptionPatch) async throws -> SettingsResponse {
        try decode(await send("PATCH", "api/v1/config/video-transcription", body: patch))
    }

    /// Explicitly downloads Cohere Transcribe 2 (and installs mlx-audio if needed) after user consent.
    @discardableResult
    func downloadVideoTranscriptionModel() async throws -> SettingsResponse {
        try decode(await send("POST", "api/v1/config/video-transcription/download", timeout: 30))
    }

    /// Cancels an active Cohere Transcribe 2 download.
    @discardableResult
    func cancelVideoTranscriptionDownload() async throws -> SettingsResponse {
        try decode(await send("POST", "api/v1/config/video-transcription/cancel-download", timeout: 15))
    }

    func fetchProfile() async throws -> ProfileResponse {
        try await get("api/v1/profile")
    }

    @discardableResult
    func saveProfile(content: String, expectedUpdatedAt: String? = nil, checkExpected: Bool = false) async throws -> ProfileResponse {
        struct Body: Encodable {
            let content: String
            let checkExpected: Bool
            let expectedUpdatedAt: String?
        }
        let response: ProfileResponse = try decode(
            await send(
                "PUT", "api/v1/profile",
                body: Body(content: content, checkExpected: checkExpected, expectedUpdatedAt: expectedUpdatedAt)
            ))
        await didMutate()
        return response
    }

    /// Turns on end-to-end encrypted sync with a relay. The passphrase derives the vault key on this Mac.
    func registerSync(serverURL: String, passphrase: String, vaultID: String?) async throws -> SyncRegisterResponse {
        struct Body: Encodable {
            let serverUrl: String
            let vaultId: String?
            let passphrase: String
        }
        let response: SyncRegisterResponse = try decode(
            await send(
                "POST", "api/v1/sync/register",
                body: Body(serverUrl: serverURL, vaultId: vaultID, passphrase: passphrase),
                timeout: 60
            ))
        await didMutate()
        return response
    }

    func handoff(captureIDs: [String], instruction: String, harness: String?) async throws -> HandoffResponse {
        struct Body: Encodable {
            let captureIds: [String]
            let instruction: String
            let harness: String?
        }
        let response: HandoffResponse = try decode(
            await send(
                "POST", "api/v1/handoff",
                body: Body(captureIds: captureIDs, instruction: instruction, harness: harness),
                timeout: 60
            ))
        await didMutate()
        return response
    }

    /// Streams `POST /api/v1/ask`. Closing the stream (cancelling the task) stops the harness.
    func ask(_ query: String, harness: String?, captureIDs: [String]? = nil) -> AsyncThrowingStream<AskEvent, Error> {
        struct Body: Encodable {
            let query: String
            let harness: String?
            let captureIds: [String]?
        }
        let url = baseURL.appendingPathComponent("api/v1/ask")
        let body = try? Self.encoder.encode(Body(query: query, harness: harness, captureIds: captureIDs))
        let session = self.session
        return AsyncThrowingStream { continuation in
            let task = Task {
                var request = URLRequest(url: url)
                request.httpMethod = "POST"
                request.httpBody = body
                request.timeoutInterval = 180
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                do {
                    let (bytes, response) = try await session.bytes(for: request)
                    let code = (response as? HTTPURLResponse)?.statusCode ?? 0
                    guard (200..<300).contains(code) else {
                        var data = Data()
                        for try await byte in bytes { data.append(byte) }
                        let parsed = Self.parseError(in: data)
                        throw DaemonError(
                            status: code,
                            code: parsed.code,
                            message: parsed.message.isEmpty ? "Ask failed (HTTP \(code))." : parsed.message
                        )
                    }
                    for try await line in bytes.lines {
                        guard line.hasPrefix("data:") else { continue }
                        let json = Data(line.dropFirst(5).utf8)
                        if let event = (try? Self.decoder.decode(AskEventWire.self, from: json))?.event {
                            continuation.yield(event)
                        }
                    }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}
