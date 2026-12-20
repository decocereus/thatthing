import Foundation

extension DaemonClient {
    func fetchFocusStatus() async {
        if let fresh: FocusStatusResponse = try? await get("api/v1/focus/status", timeout: 4),
            focusStatus != fresh
        {
            focusStatus = fresh
        }
    }

    func logFocusAction(_ action: String, commitmentId: String? = nil, delta: Int? = nil) async {
        struct Body: Encodable {
            let commitmentId: String?
            let action: String
            let delta: Int?
            let source: String
        }
        let body = Body(commitmentId: commitmentId, action: action, delta: delta, source: "macos")
        if let data = try? await send("POST", "api/v1/focus/log", body: body, timeout: 6),
            let fresh: FocusStatusResponse = try? decode(data)
        {
            focusStatus = fresh
        } else {
            await fetchFocusStatus()
        }
    }

    func grantFocusPass(scope: String = "day", target: String? = nil, durationMinutes: Int = 120, reason: String? = nil) async {
        struct Body: Encodable {
            let scope: String
            let target: String?
            let durationMinutes: Int
            let reason: String?
        }
        let body = Body(scope: scope, target: target, durationMinutes: durationMinutes, reason: reason)
        _ = try? await send("POST", "api/v1/focus/pass", body: body, timeout: 6)
        await fetchFocusStatus()
    }

    func setFocusMode(_ mode: String, delivery: String? = nil) async {
        struct Body: Encodable {
            let mode: String
            let delivery: String?
        }
        let body = Body(mode: mode, delivery: delivery)
        if let data = try? await send("POST", "api/v1/focus/mode", body: body, timeout: 6),
            let fresh: FocusStatusResponse = try? decode(data)
        {
            focusStatus = fresh
        } else {
            await fetchFocusStatus()
        }
    }

    func fetchFocusDiagnostics(limit: Int = 40) async throws -> FocusDiagnosticsResponse {
        try await get(
            "api/v1/focus/diagnostics",
            query: [URLQueryItem(name: "limit", value: String(limit))],
            timeout: 6)
    }

    func sendFocusFeedback(interventionId: String, verdict: String) async {
        struct Body: Encodable {
            let interventionId: String
            let verdict: String
        }
        _ = try? await send("POST", "api/v1/focus/feedback", body: Body(interventionId: interventionId, verdict: verdict), timeout: 6)
        await fetchFocusStatus()
    }
}
