import Combine
import Foundation

struct DaemonError: LocalizedError, Equatable {
    let status: Int
    let code: String?
    let message: String

    init(status: Int, code: String? = nil, message: String) {
        self.status = status
        self.code = code
        self.message = message
    }

    var errorDescription: String? {
        message.isEmpty ? "The local daemon returned HTTP \(status)." : message
    }
}

struct CaptureQuery: Equatable {
    var text: String = ""
    var type: String?
    var limit: Int = 200
}

@MainActor
final class DaemonClient: ObservableObject {
    private(set) var baseURL: URL
    private(set) var bearerToken: String?
    let session: URLSession

    @Published private(set) var isRemote: Bool = false
    @Published private(set) var remoteHostLabel: String?
    @Published private(set) var status: DaemonStatus?
    @Published private(set) var scan: ScanReport?
    @Published var focusStatus: FocusStatusResponse?
    @Published private(set) var isConnected: Bool = false
    @Published private(set) var lastError: String?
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

    private static let reconnectDelays: [Duration] = [.milliseconds(500), .seconds(1), .seconds(2), .seconds(5)]
    private static let eventCoalescing: Duration = .milliseconds(60)
    private static let fallbackRefreshInterval: Duration = .seconds(60)
    private static let eventStreamIdleTimeout: TimeInterval = 90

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

    static let decoder = JSONDecoder()

    init(baseURLString: String? = nil, session: URLSession = .shared) {
        self.session = session
        if let baseURLString {
            self.baseURL = URL(string: baseURLString) ?? URL(string: "http://127.0.0.1:47821")!
            self.bearerToken = nil
            self.isRemote = false
            self.remoteHostLabel = nil
            return
        }
        if let remote = RemoteVaultConnection.loadActive() {
            self.baseURL = remote.url
            self.bearerToken = remote.token.isEmpty ? nil : remote.token
            self.isRemote = true
            self.remoteHostLabel = remote.hostLabel
            ImageCache.shared.setRemoteAuth(host: remote.url.host, bearer: self.bearerToken)
        } else {
            let raw = ProcessInfo.processInfo.environment["THATTHING_DAEMON_URL"] ?? "http://127.0.0.1:47821"
            self.baseURL = URL(string: raw) ?? URL(string: "http://127.0.0.1:47821")!
            self.bearerToken = nil
            self.isRemote = false
            self.remoteHostLabel = nil
        }
    }

    func applyRemoteConnection(_ conn: RemoteVaultConnection?) async {
        stopManagedDaemon()
        hasEverConnectedStream = false
        lastEventRevision = nil
        isConnected = false
        lastError = nil
        status = nil
        focusStatus = nil
        if let conn {
            baseURL = conn.url
            bearerToken = conn.token.isEmpty ? nil : conn.token
            isRemote = true
            remoteHostLabel = conn.hostLabel
            ImageCache.shared.setRemoteAuth(host: conn.url.host, bearer: bearerToken)
        } else {
            baseURL = URL(string: "http://127.0.0.1:47821")!
            bearerToken = nil
            isRemote = false
            remoteHostLabel = nil
            ImageCache.shared.setRemoteAuth(host: nil, bearer: nil)
        }
        revision += 1
        await ensureDaemonRunning()
    }

    static func pathSegment(_ raw: String) -> String {
        let allowed = CharacterSet.urlPathAllowed.subtracting(CharacterSet(charactersIn: "/?&#%"))
        return raw.addingPercentEncoding(withAllowedCharacters: allowed) ?? raw
    }

    func ensureDaemonRunning() async {
        defer { startEventStream() }
        if await checkHealth() {
            await refreshAll()
            return
        }
        if isRemote {
            lastError = "Can't reach remote vault at \(remoteHostLabel ?? baseURL.absoluteString)."
            return
        }
        guard let binary = Self.locateThingBinary() else {
            lastError = "The local daemon is not running and no `thing` binary was found. Run `thing daemon` in a terminal."
            return
        }

        let process = Process()
        process.executableURL = binary
        var args = ["daemon"]
        if let host = baseURL.host, let port = baseURL.port {
            let bindHost = host.contains(":") ? "[\(host)]" : host
            args += ["--bind", "\(bindHost):\(port)"]
        }
        process.arguments = args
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
            lastError = "Could not launch the local daemon: \(error.localizedDescription)"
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
        lastError = "The local daemon started but did not answer on \(baseURL.absoluteString)."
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

    static func locateThingBinary() -> URL? {
        let fm = FileManager.default
        var candidates: [URL] = []

        if let override = ProcessInfo.processInfo.environment["THATTHING_BIN"] {
            candidates.append(URL(fileURLWithPath: override))
        }
        if let resources = Bundle.main.resourceURL {
            candidates.append(resources.appendingPathComponent("thing"))
        }

        var devRoots: [URL] = [URL(fileURLWithPath: fm.currentDirectoryPath)]
        if let executable = Bundle.main.executableURL {
            devRoots.insert(executable.deletingLastPathComponent(), at: 0)
        }
        for root in devRoots {
            var dir = root.standardizedFileURL
            for _ in 0..<8 {
                candidates.append(dir.appendingPathComponent("target/release/thing"))
                candidates.append(dir.appendingPathComponent("target/debug/thing"))
                let parent = dir.deletingLastPathComponent()
                if parent.path == dir.path { break }
                dir = parent
            }
        }

        candidates.append(URL(fileURLWithPath: "/opt/homebrew/bin/thing"))
        candidates.append(URL(fileURLWithPath: "/usr/local/bin/thing"))
        candidates.append(fm.homeDirectoryForCurrentUser.appendingPathComponent(".cargo/bin/thing"))

        return candidates.first { fm.isExecutableFile(atPath: $0.path) }
    }

    func checkHealth() async -> Bool {
        let healthy = (try? await send("GET", "api/v1/health", timeout: 3)) != nil
        if isConnected != healthy { isConnected = healthy }
        return healthy
    }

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

    private func readEventStream() async -> Bool {
        var request = URLRequest(url: baseURL.appendingPathComponent("api/v1/events"))
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        if let bearerToken, !bearerToken.isEmpty {
            request.setValue("Bearer \(bearerToken)", forHTTPHeaderField: "Authorization")
        }
        request.timeoutInterval = Self.eventStreamIdleTimeout
        var wentLive = false
        do {
            let (bytes, response) = try await Self.eventSession.bytes(for: request)
            guard (response as? HTTPURLResponse)?.statusCode == 200 else { return false }
            for try await line in bytes.lines {
                guard line.hasPrefix("data:") else { continue }
                let json = Data(line.dropFirst("data:".count).utf8)
                guard let event = try? Self.decoder.decode(DaemonEvent.self, from: json) else { continue }
                if event.kind == "connected" { wentLive = true }
                handle(event)
            }
        } catch {
        }
        return wentLive
    }

    private func handle(_ event: DaemonEvent) {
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
        if isReconnect || lastEventRevision != event.revision {
            lastEventRevision = event.revision
            scheduleRefresh()
        }
    }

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
                await self.fetchFocusStatus()
                guard !Task.isCancelled else { return }
                self.revision += 1
            }
        }
    }

    private func eventStreamDidDrop(wentLive: Bool) {
        if isConnected { isConnected = false }
        if wentLive { lastFallbackRefresh = .now }
    }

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

    func refreshAll() async {
        async let status: Void = fetchStatus()
        async let scan: Void = fetchScan()
        async let focus: Void = fetchFocusStatus()
        _ = await (status, scan, focus)
    }

    func fetchStatus() async {
        do {
            let fresh: DaemonStatus = try await get("api/v1/status", timeout: isRemote ? 12 : 6)
            if status != fresh { status = fresh }
            if !isConnected { isConnected = true }
            if lastError != nil { lastError = nil }
        } catch {
            if isConnected { isConnected = false }
            lastError =
                isRemote
                ? "Can't reach remote vault at \(remoteHostLabel ?? baseURL.absoluteString)."
                : "Can't reach the local daemon at \(baseURL.absoluteString)."
        }
    }

    func fetchScan() async {
        guard !isRemote else { return }
        if let fresh: ScanReport = try? await get("api/v1/scan"), scan != fresh {
            scan = fresh
        }
    }

    func registerMcp(harness: String) async throws {
        _ = try await send("POST", "api/v1/harnesses/register-mcp", body: ["harness": harness])
        await fetchScan()
    }

    func fetchCaptures(_ query: CaptureQuery) async throws -> [SearchHit] {
        try await fetchCapturesPage(query, cursor: nil).items
    }

    func fetchCapturesPage(_ query: CaptureQuery, cursor: String? = nil) async throws -> CapturePage {
        let text = query.text.trimmingCharacters(in: .whitespacesAndNewlines)
        var items = [URLQueryItem(name: "limit", value: String(query.limit))]
        if !text.isEmpty { items.append(URLQueryItem(name: "q", value: text)) }
        if let type = query.type { items.append(URLQueryItem(name: "type", value: type)) }
        if text.isEmpty, let cursor, !cursor.isEmpty {
            items.append(URLQueryItem(name: "cursor", value: cursor))
        }
        let path = text.isEmpty ? "api/v1/captures" : "api/v1/search"
        let (data, http) = try await performWithResponse("GET", path, query: items, body: nil, timeout: 30)
        let hits: [SearchHit] = try decode(data)
        let next = http.value(forHTTPHeaderField: "X-Next-Cursor")
        return CapturePage(items: hits, nextCursor: next?.isEmpty == false ? next : nil)
    }

    func fetchCaptureDetail(id: String) async throws -> CaptureItemResponse {
        try await get("api/v1/captures/\(Self.pathSegment(id))")
    }

    func submitCapture(_ payload: CaptureRequestPayload) async throws -> CaptureItemResponse {
        let item: CaptureItemResponse = try await decode(send("POST", "api/v1/capture", body: payload, timeout: 90))
        await didMutate()
        return item
    }

    func updateCapture(id: String, patch: CapturePatch) async throws -> CaptureItemResponse {
        let item: CaptureItemResponse = try await decode(send("PATCH", "api/v1/captures/\(Self.pathSegment(id))", body: patch))
        await didMutate()
        return item
    }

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
        _ = try await send("DELETE", "api/v1/captures/\(Self.pathSegment(id))")
        await didMutate()
    }

    func fetchPreview(url: String) async throws -> PreviewResponse {
        try await decode(send("POST", "api/v1/preview", body: ["url": url], timeout: 20))
    }

    func attachmentURL(for attachmentPath: String?) -> URL? {
        guard let name = attachmentPath?.split(separator: "/").last, !name.isEmpty else { return nil }
        return baseURL.appendingPathComponent("api/v1/attachments").appendingPathComponent(String(name))
    }

    func imageURL(for capture: any CaptureDescribing) -> URL? {
        attachmentURL(for: capture.attachmentPath)
            ?? capture.thumbnailURL.flatMap { URL(string: $0) }
            ?? Self.youTubeThumbnail(for: capture.sourceURL, quality: "mqdefault")
    }

    static func youTubeThumbnail(for sourceURL: String?, quality: String) -> URL? {
        guard let id = PageExtractor.youTubeVideoID(sourceURL) else { return nil }
        return URL(string: "https://i.ytimg.com/vi/\(id)/\(quality).jpg")
    }

    func triggerSync(passphrase: String?) async throws -> SyncCycleReport {
        let report: SyncCycleReport = try await decode(
            send("POST", "api/v1/sync", body: ["passphrase": passphrase], timeout: 180)
        )
        await didMutate()
        return report
    }

    func didMutate() async {
        if eventStreamTask != nil && isConnected {
            scheduleRefresh()
            return
        }
        await fetchStatus()
        revision += 1
    }

    func get<T: Decodable>(
        _ path: String, query: [URLQueryItem] = [], timeout: TimeInterval = 30
    ) async throws -> T {
        try decode(await send("GET", path, query: query, timeout: timeout))
    }

    func decode<T: Decodable>(_ data: Data) throws -> T {
        try Self.decoder.decode(T.self, from: data)
    }

    func send(
        _ method: String, _ path: String, query: [URLQueryItem] = [], timeout: TimeInterval = 30
    ) async throws -> Data {
        try await performWithResponse(method, path, query: query, body: nil, timeout: timeout).0
    }

    func send<Body: Encodable>(
        _ method: String, _ path: String, body: Body, timeout: TimeInterval = 30
    ) async throws -> Data {
        try await performWithResponse(method, path, query: [], body: Self.encoder.encode(body), timeout: timeout).0
    }

    func performWithResponse(
        _ method: String, _ path: String, query: [URLQueryItem], body: Data?, timeout: TimeInterval
    ) async throws -> (Data, HTTPURLResponse) {
        var components = URLComponents(
            url: baseURL.appendingPathComponent(path), resolvingAgainstBaseURL: false
        )!
        if !query.isEmpty { components.queryItems = query }
        var request = URLRequest(url: components.url!)
        request.httpMethod = method
        request.timeoutInterval = timeout
        if let bearerToken, !bearerToken.isEmpty {
            request.setValue("Bearer \(bearerToken)", forHTTPHeaderField: "Authorization")
        }
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
        }
        let started = ContinuousClock.now
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            if !(error is CancellationError), !path.hasSuffix("health") {
                let ms = Int((ContinuousClock.now - started) / .milliseconds(1))
                let ns = error as NSError
                Diagnostics.log(
                    "http_transport_error", level: "error",
                    fields: [
                        "method": method, "path": path, "ms": "\(ms)", "error_kind": "\(ns.domain):\(ns.code)",
                    ])
            }
            throw error
        }
        guard let http = response as? HTTPURLResponse else {
            throw DaemonError(status: 0, message: "Invalid response from the local daemon.")
        }
        let code = http.statusCode
        guard (200..<300).contains(code) else {
            let parsed = Self.parseError(in: data)
            let ms = Int((ContinuousClock.now - started) / .milliseconds(1))
            Diagnostics.log(
                "http_error", level: "error",
                fields: [
                    "method": method,
                    "path": path,
                    "status": "\(code)",
                    "ms": "\(ms)",
                    "error_kind": parsed.code ?? "http_\(code)",
                ])
            throw DaemonError(status: code, code: parsed.code, message: parsed.message)
        }
        return (data, http)
    }

    static func parseError(in data: Data) -> (code: String?, message: String) {
        if let envelope = try? Self.decoder.decode(ApiErrorBody.self, from: data),
            envelope.error != nil || envelope.code != nil
        {
            return (envelope.code, envelope.error ?? "")
        }
        if let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            let code = object["code"] as? String
            for key in ["error", "message", "detail"] {
                if let text = object[key] as? String { return (code, text) }
            }
        }
        let text = String(data: data, encoding: .utf8) ?? ""
        return (nil, String(text.trimmingCharacters(in: .whitespacesAndNewlines).prefix(200)))
    }
}
