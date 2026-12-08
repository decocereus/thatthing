import Combine
import Foundation

struct DaemonError: LocalizedError {
    let status: Int
    let message: String

    var errorDescription: String? {
        message.isEmpty ? "The Engram daemon returned HTTP \(status)." : message
    }
}

/// The filters the daemon's list and search endpoints accept.
struct CaptureQuery: Equatable {
    var text: String = ""
    var space: String?
    var type: String?
    var pinnedOnly: Bool = false
    var includeArchived: Bool = false
    var limit: Int = 200
}

@MainActor
final class DaemonClient: ObservableObject {
    let baseURL: URL

    @Published private(set) var status: DaemonStatus?
    @Published private(set) var scan: ScanReport?
    @Published private(set) var isConnected: Bool = false
    @Published private(set) var lastError: String?
    /// Increments whenever captures or spaces change, here or from an agent. Views reload on it.
    @Published private(set) var revision: Int = 0

    private var daemonProcess: Process?
    private var daemonLogSink: Diagnostics.DaemonLogSink?
    private var eventStreamTask: Task<Void, Never>?
    private var refreshTask: Task<Void, Never>?
    private var ocrAttachTasks: [UUID: Task<Void, Never>] = [:]
    private var needsRefresh = false
    private var hasEverConnectedStream = false
    private var lastEventRevision: UInt64?
    private var lastFallbackRefresh = ContinuousClock.now

    /// Waits between reconnect attempts; the last one repeats.
    private static let reconnectDelays: [Duration] = [.milliseconds(500), .seconds(1), .seconds(2), .seconds(5)]
    /// How long to let a burst of events settle before reloading once.
    private static let eventCoalescing: Duration = .milliseconds(60)
    /// While the event stream is down, how often to check status for changes.
    private static let fallbackRefreshInterval: Duration = .seconds(60)
    /// The daemon pings every 20s, so a stream silent this long is dead.
    private static let eventStreamIdleTimeout: TimeInterval = 90

    /// Its own session so the long-lived stream never shares limits or timeouts with API calls.
    private static let eventSession: URLSession = {
        let config = URLSessionConfiguration.default
        config.timeoutIntervalForRequest = eventStreamIdleTimeout
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        return URLSession(configuration: config)
    }()

    static let encoder: JSONEncoder = {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        return encoder
    }()

    private static let decoder = JSONDecoder()

    init(baseURLString: String? = nil) {
        let raw = baseURLString
            ?? ProcessInfo.processInfo.environment["ENGRAM_DAEMON_URL"]
            ?? "http://127.0.0.1:47821"
        baseURL = URL(string: raw) ?? URL(string: "http://127.0.0.1:47821")!
    }

    /// The Streamable HTTP MCP endpoint any agent can connect to.
    var mcpEndpoint: String {
        baseURL.appendingPathComponent("mcp").absoluteString
    }

    // MARK: - Daemon lifecycle

    func ensureDaemonRunning() async {
        defer { startEventStream() }
        if await checkHealth() {
            await refreshAll()
            return
        }
        guard let binary = Self.locateEngramBinary() else {
            lastError = "The Engram daemon is not running and no `engram` binary was found. Run `engram daemon` in a terminal."
            return
        }

        let process = Process()
        process.executableURL = binary
        process.arguments = ["daemon"]
        let logSink = Diagnostics.makeDaemonLogSink()
        process.standardOutput = logSink.pipe
        process.standardError = logSink.pipe
        do {
            try process.run()
            logSink.closeParentWriteHandle()
            daemonLogSink = logSink
            daemonProcess = process
            Diagnostics.log("daemon_spawned", fields: ["pid": "\(process.processIdentifier)", "binary": binary.lastPathComponent])
        } catch {
            logSink.close()
            let ns = error as NSError
            lastError = "Could not launch the Engram daemon: \(error.localizedDescription)"
            Diagnostics.log("daemon_spawn_failed", level: "error", fields: ["error_kind": "\(ns.domain):\(ns.code)"])
            return
        }
        for _ in 0..<30 {
            try? await Task.sleep(for: .milliseconds(150))
            if await checkHealth() {
                Diagnostics.log("daemon_ready", fields: ["url": baseURL.absoluteString])
                await refreshAll()
                return
            }
        }
        lastError = "The Engram daemon started but did not answer on \(baseURL.absoluteString)."
        Diagnostics.log("daemon_health_timeout", level: "error", fields: ["url": baseURL.absoluteString])
    }

    func stopManagedDaemon() {
        eventStreamTask?.cancel()
        eventStreamTask = nil
        refreshTask?.cancel()
        refreshTask = nil
        for task in ocrAttachTasks.values {
            task.cancel()
        }
        ocrAttachTasks.removeAll()
        daemonProcess?.terminate()
        daemonProcess = nil
        daemonLogSink?.close()
        daemonLogSink = nil
    }

    /// Looks in the app bundle, then a dev checkout's `target/` above the executable
    /// or working directory, then the usual install locations.
    static func locateEngramBinary() -> URL? {
        let fm = FileManager.default
        var candidates: [URL] = []

        if let override = ProcessInfo.processInfo.environment["ENGRAM_BIN"] {
            candidates.append(URL(fileURLWithPath: override))
        }
        if let resources = Bundle.main.resourceURL {
            candidates.append(resources.appendingPathComponent("engram"))
        }

        var devRoots: [URL] = [URL(fileURLWithPath: fm.currentDirectoryPath)]
        if let executable = Bundle.main.executableURL {
            devRoots.insert(executable.deletingLastPathComponent(), at: 0)
        }
        for root in devRoots {
            var dir = root.standardizedFileURL
            for _ in 0..<8 {
                candidates.append(dir.appendingPathComponent("target/release/engram"))
                candidates.append(dir.appendingPathComponent("target/debug/engram"))
                let parent = dir.deletingLastPathComponent()
                if parent.path == dir.path { break }
                dir = parent
            }
        }

        candidates.append(URL(fileURLWithPath: "/opt/homebrew/bin/engram"))
        candidates.append(URL(fileURLWithPath: "/usr/local/bin/engram"))
        candidates.append(fm.homeDirectoryForCurrentUser.appendingPathComponent(".cargo/bin/engram"))

        return candidates.first { fm.isExecutableFile(atPath: $0.path) }
    }

    func checkHealth() async -> Bool {
        let healthy = (try? await send("GET", "api/health", timeout: 3)) != nil
        if isConnected != healthy { isConnected = healthy }
        return healthy
    }

    // MARK: - Live events

    /// Follows the daemon's event stream so changes from agents, the CLI, background
    /// enrichment, sync, and other editors show up right away. Reconnects on its own.
    private func startEventStream() {
        guard eventStreamTask == nil else { return }
        eventStreamTask = Task { [weak self] in
            var failures = 0
            while !Task.isCancelled {
                guard let wentLive = await self?.readEventStream() else { return }
                if Task.isCancelled { return }
                self?.eventStreamDidDrop(wentLive: wentLive)
                let delays = Self.reconnectDelays
                let delayIndex = wentLive ? 0 : min(failures, delays.count - 1)
                failures = wentLive ? 0 : failures + 1
                try? await Task.sleep(for: delays[delayIndex])
                await self?.fallbackRefreshIfDue()
            }
        }
    }

    /// Reads `GET /api/events` until it ends or fails. Returns whether it got as far as `connected`.
    private func readEventStream() async -> Bool {
        var request = URLRequest(url: baseURL.appendingPathComponent("api/events"))
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        request.timeoutInterval = Self.eventStreamIdleTimeout
        var wentLive = false
        do {
            let (bytes, response) = try await Self.eventSession.bytes(for: request)
            guard (response as? HTTPURLResponse)?.statusCode == 200 else { return false }
            // Every event carries its kind inside the JSON `data:` line, so the
            // `event:` lines and keep-alive comments can be skipped.
            for try await line in bytes.lines {
                guard line.hasPrefix("data:") else { continue }
                let json = Data(line.dropFirst("data:".count).utf8)
                guard let event = try? Self.decoder.decode(DaemonEvent.self, from: json) else { continue }
                if event.kind == "connected" { wentLive = true }
                handle(event)
            }
        } catch {
            // Cancelled, refused, or dropped: the caller reconnects.
        }
        return wentLive
    }

    private func handle(_ event: DaemonEvent) {
        // Every change reloads the views once per burst. That includes `agent_read`, so the
        // Brain lights a dot in the accent colour as soon as an agent opens it over MCP.
        guard event.kind == "connected" else {
            lastEventRevision = max(lastEventRevision ?? 0, event.revision)
            scheduleRefresh()
            return
        }
        if !isConnected { isConnected = true }
        if lastError != nil { lastError = nil }
        lastFallbackRefresh = .now
        let isReconnect = hasEverConnectedStream
        hasEverConnectedStream = true
        // Always refresh after a reconnect (handles daemon restarts at rev 0) or revision drift.
        if isReconnect || lastEventRevision != event.revision {
            lastEventRevision = event.revision
            scheduleRefresh()
        }
    }

    /// Reloads once per burst of events without overlapping in-flight status fetches.
    private func scheduleRefresh() {
        needsRefresh = true
        guard refreshTask == nil else { return }
        refreshTask = Task { [weak self] in
            defer { self?.refreshTask = nil }
            while let self, !Task.isCancelled, self.needsRefresh {
                self.needsRefresh = false
                try? await Task.sleep(for: Self.eventCoalescing)
                guard !Task.isCancelled else { return }
                await self.fetchStatus()
                guard !Task.isCancelled else { return }
                self.revision += 1
            }
        }
    }

    private func eventStreamDidDrop(wentLive: Bool) {
        if isConnected { isConnected = false }
        if wentLive { lastFallbackRefresh = .now }
    }

    /// While the event stream is down, still notice changes about once a minute.
    private func fallbackRefreshIfDue() async {
        guard ContinuousClock.now - lastFallbackRefresh >= Self.fallbackRefreshInterval else { return }
        lastFallbackRefresh = .now
        await refreshIfStatusChanged()
    }

    private func refreshIfStatusChanged() async {
        let before = status
        await fetchStatus()
        guard let after = status else { return }
        guard let before else {
            revision += 1
            return
        }
        if before.captureCount != after.captureCount
            || before.pinnedCount != after.pinnedCount
            || before.typeCounts != after.typeCounts
            || before.spaceCounts != after.spaceCounts
        {
            revision += 1
        }
    }

    // MARK: - Status and agents

    func refreshAll() async {
        async let status: Void = fetchStatus()
        async let scan: Void = fetchScan()
        _ = await (status, scan)
    }

    func fetchStatus() async {
        do {
            let fresh: DaemonStatus = try await get("api/status", timeout: 6)
            if status != fresh { status = fresh }
            if !isConnected { isConnected = true }
            if lastError != nil { lastError = nil }
        } catch {
            if isConnected { isConnected = false }
            lastError = "Can't reach the Engram daemon at \(baseURL.absoluteString)."
        }
    }

    func fetchScan() async {
        if let fresh: ScanReport = try? await get("api/scan"), scan != fresh {
            scan = fresh
        }
    }

    /// Registers Engram's MCP server with one agent, or with every detected one for `"all"`.
    func registerMcp(harness: String) async throws {
        _ = try await send("POST", "api/harnesses/register-mcp", body: ["harness": harness])
        await fetchScan()
    }

    // MARK: - Captures

    func fetchCaptures(_ query: CaptureQuery) async throws -> [SearchHit] {
        let text = query.text.trimmingCharacters(in: .whitespacesAndNewlines)
        var items = [URLQueryItem(name: "limit", value: String(query.limit))]
        if !text.isEmpty { items.append(URLQueryItem(name: "q", value: text)) }
        if let space = query.space { items.append(URLQueryItem(name: "space", value: space)) }
        if let type = query.type { items.append(URLQueryItem(name: "type", value: type)) }
        if query.pinnedOnly { items.append(URLQueryItem(name: "pinned", value: "true")) }
        if query.includeArchived { items.append(URLQueryItem(name: "include_archived", value: "true")) }
        return try await get(text.isEmpty ? "api/captures" : "api/search", query: items)
    }

    func fetchCaptureDetail(id: String) async throws -> CaptureItemResponse {
        try await get("api/captures/\(id)")
    }

    func submitCapture(_ payload: CaptureRequestPayload) async throws -> CaptureItemResponse {
        let item: CaptureItemResponse = try await decode(send("POST", "api/capture", body: payload, timeout: 90))
        await didMutate()
        return item
    }

    func updateCapture(id: String, patch: CapturePatch) async throws -> CaptureItemResponse {
        let item: CaptureItemResponse = try await decode(send("PATCH", "api/captures/\(id)", body: patch))
        await didMutate()
        return item
    }

    /// Sends a screenshot's OCR text once `recognition` finishes, for a capture saved before it did.
    /// Waits at most `timeout`, then stops recognition. Not tied to the HUD, so closing it doesn't cancel this.
    func attachOCRText(toCapture id: String, from recognition: Task<String?, Never>, timeout: Duration = .seconds(5)) {
        let token = UUID()
        ocrAttachTasks[token] = Task { [weak self] in
            defer { self?.ocrAttachTasks.removeValue(forKey: token) }
            let text = await withTaskCancellationHandler {
                await withTaskGroup(of: String?.self) { group in
                    group.addTask { await recognition.value }
                    group.addTask {
                        guard (try? await Task.sleep(for: timeout)) != nil else { return nil }
                        recognition.cancel()
                        return nil
                    }
                    let first = await group.next() ?? nil
                    group.cancelAll()
                    return first
                }
            } onCancel: {
                recognition.cancel()
            }
            guard !Task.isCancelled, let text, let self else { return }
            _ = try? await self.updateCapture(id: id, patch: CapturePatch(ocrText: text))
        }
    }

    func deleteCapture(id: String) async throws {
        _ = try await send("DELETE", "api/captures/\(id)")
        await didMutate()
    }

    func enrichCapture(id: String) async throws -> CaptureItemResponse {
        let item: CaptureItemResponse = try await decode(send("POST", "api/captures/\(id)/enrich", timeout: 120))
        await didMutate()
        return item
    }

    func fetchPreview(url: String) async throws -> PreviewResponse {
        try await decode(send("POST", "api/preview", body: ["url": url], timeout: 20))
    }

    /// `attachment_path` is vault-relative (`attachments/01J.png`); the daemon serves it by filename.
    func attachmentURL(for attachmentPath: String?) -> URL? {
        guard let name = attachmentPath?.split(separator: "/").last, !name.isEmpty else { return nil }
        return baseURL.appendingPathComponent("api/attachments").appendingPathComponent(String(name))
    }

    /// The best image for a capture: its own attachment first, then the remote thumbnail.
    /// A YouTube capture saved without a thumbnail gets the one YouTube serves for its video ID.
    func imageURL(for capture: any CaptureDescribing) -> URL? {
        attachmentURL(for: capture.attachmentPath)
            ?? capture.thumbnailURL.flatMap { URL(string: $0) }
            ?? Self.youTubeThumbnail(for: capture.sourceURL, quality: "mqdefault")
    }

    /// `quality` is one of YouTube's file names: `mqdefault` (320 wide, 16:9), `hqdefault`, `maxresdefault`.
    static func youTubeThumbnail(for sourceURL: String?, quality: String) -> URL? {
        guard let id = PageExtractor.youTubeVideoID(sourceURL) else { return nil }
        return URL(string: "https://i.ytimg.com/vi/\(id)/\(quality).jpg")
    }

    // MARK: - Spaces

    func createSpace(name: String, description: String) async throws {
        _ = try await send("POST", "api/spaces", body: ["name": name, "description": description])
        await didMutate()
    }

    func deleteSpace(slug: String) async throws {
        _ = try await send("DELETE", "api/spaces/\(slug)")
        await didMutate()
    }

    // MARK: - Sync

    func triggerSync(passphrase: String?) async throws -> SyncCycleReport {
        let report: SyncCycleReport = try await decode(
            send("POST", "api/sync", body: ["passphrase": passphrase], timeout: 180)
        )
        await didMutate()
        return report
    }

    // MARK: - Transport

    func didMutate() async {
        await fetchStatus()
        revision += 1
    }

    func get<T: Decodable>(
        _ path: String, query: [URLQueryItem] = [], timeout: TimeInterval = 30
    ) async throws -> T {
        try decode(await send("GET", path, query: query, timeout: timeout))
    }

    func decode<T: Decodable>(_ data: Data) throws -> T {
        try JSONDecoder().decode(T.self, from: data)
    }

    func send(
        _ method: String, _ path: String, query: [URLQueryItem] = [], timeout: TimeInterval = 30
    ) async throws -> Data {
        try await perform(method, path, query: query, body: nil, timeout: timeout)
    }

    func send<Body: Encodable>(
        _ method: String, _ path: String, body: Body, timeout: TimeInterval = 30
    ) async throws -> Data {
        try await perform(method, path, query: [], body: Self.encoder.encode(body), timeout: timeout)
    }

    private func perform(
        _ method: String, _ path: String, query: [URLQueryItem], body: Data?, timeout: TimeInterval
    ) async throws -> Data {
        var components = URLComponents(
            url: baseURL.appendingPathComponent(path), resolvingAgainstBaseURL: false
        )!
        if !query.isEmpty { components.queryItems = query }
        var request = URLRequest(url: components.url!)
        request.httpMethod = method
        request.timeoutInterval = timeout
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
        }
        let started = ContinuousClock.now
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await URLSession.shared.data(for: request)
        } catch {
            if !(error is CancellationError), path != "api/health" {
                let ms = Int((ContinuousClock.now - started) / .milliseconds(1))
                let ns = error as NSError
                Diagnostics.log("http_transport_error", level: "error", fields: [
                    "method": method, "path": path, "ms": "\(ms)", "error_kind": "\(ns.domain):\(ns.code)",
                ])
            }
            throw error
        }
        let code = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(code) else {
            let msg = Self.errorMessage(in: data)
            let ms = Int((ContinuousClock.now - started) / .milliseconds(1))
            Diagnostics.log("http_error", level: "error", fields: [
                "method": method, "path": path, "status": "\(code)", "ms": "\(ms)", "error_kind": "http_\(code)",
            ])
            throw DaemonError(status: code, message: msg)
        }
        return data
    }

    /// Daemon errors arrive as `{"error": "..."}` or as plain text.
    private static func errorMessage(in data: Data) -> String {
        if let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            for key in ["error", "message", "detail"] {
                if let text = object[key] as? String { return text }
            }
        }
        let text = String(data: data, encoding: .utf8) ?? ""
        return String(text.trimmingCharacters(in: .whitespacesAndNewlines).prefix(200))
    }
}
