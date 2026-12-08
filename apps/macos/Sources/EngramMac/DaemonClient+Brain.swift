import Foundation

/// Calls behind the Ask, Brain, Library card and agent screens.
extension DaemonClient {
    // MARK: - Brain

    /// `root` is "brain", "space:<slug>" or "group:<slug>/<path>".
    func fetchBrainGraph(root: String = "brain", maxPoints: Int = 1500) async throws -> BrainGraph {
        try await get("api/brain/graph", query: [
            URLQueryItem(name: "root", value: root),
            URLQueryItem(name: "max_points", value: String(maxPoints)),
        ])
    }

    // MARK: - Captures

    func fetchRelated(id: String, limit: Int = 8) async throws -> [RelatedHit] {
        try await get("api/captures/\(id)/related", query: [URLQueryItem(name: "limit", value: String(limit))])
    }

    /// Counts one open from the app. Returns the access and agent-read totals.
    @discardableResult
    func recordAccess(id: String) async throws -> AccessReport {
        try decode(await send("POST", "api/captures/\(id)/access"))
    }

    func addLink(from id: String, to target: String) async throws {
        struct Body: Encodable { let target: String; let source = "user" }
        _ = try await send("POST", "api/captures/\(id)/links", body: Body(target: target))
        await didMutate()
    }

    func removeLink(from id: String, to target: String) async throws {
        _ = try await send("DELETE", "api/captures/\(id)/links/\(target)")
        await didMutate()
    }

    // MARK: - Agents

    func fetchHarnessStatus(recheck: Bool = false) async throws -> [HarnessStatus] {
        recheck
            ? try decode(await send("POST", "api/harnesses/recheck"))
            : try await get("api/harnesses/status")
    }

    /// Turns on end-to-end encrypted sync with a relay. The passphrase derives the vault key on this Mac.
    func registerSync(serverURL: String, passphrase: String, vaultID: String?) async throws -> SyncRegisterResponse {
        struct Body: Encodable {
            let serverUrl: String
            let vaultId: String?
            let passphrase: String
        }
        let response: SyncRegisterResponse = try decode(await send(
            "POST", "api/sync/register",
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
        let response: HandoffResponse = try decode(await send(
            "POST", "api/handoff",
            body: Body(captureIds: captureIDs, instruction: instruction, harness: harness),
            timeout: 60
        ))
        await didMutate()
        return response
    }

    /// Streams `POST /api/ask`. Closing the stream (cancelling the task) stops the harness.
    func ask(_ query: String, harness: String?, captureIDs: [String]? = nil) -> AsyncThrowingStream<AskEvent, Error> {
        struct Body: Encodable {
            let query: String
            let harness: String?
            let captureIds: [String]?
        }
        let url = baseURL.appendingPathComponent("api/ask")
        let body = try? Self.encoder.encode(Body(query: query, harness: harness, captureIds: captureIDs))
        return AsyncThrowingStream { continuation in
            let task = Task {
                var request = URLRequest(url: url)
                request.httpMethod = "POST"
                request.httpBody = body
                request.timeoutInterval = 180
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                do {
                    let (bytes, response) = try await URLSession.shared.bytes(for: request)
                    let code = (response as? HTTPURLResponse)?.statusCode ?? 0
                    guard (200..<300).contains(code) else {
                        var data = Data()
                        for try await byte in bytes { data.append(byte) }
                        let message = (try? JSONSerialization.jsonObject(with: data) as? [String: Any])?["error"] as? String
                        throw DaemonError(status: code, message: message ?? "Ask failed (HTTP \(code)).")
                    }
                    for try await line in bytes.lines {
                        guard line.hasPrefix("data:") else { continue }
                        let json = Data(line.dropFirst(5).utf8)
                        if let event = (try? JSONDecoder().decode(AskEventWire.self, from: json))?.event {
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
