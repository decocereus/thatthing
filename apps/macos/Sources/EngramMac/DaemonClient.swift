import Foundation
import Combine

@MainActor
final class DaemonClient: ObservableObject {
    let baseURL: URL
    private var daemonProcess: Process?

    @Published var status: DaemonStatus?
    @Published var scan: ScanReport?
    @Published var captures: [SearchHit] = []
    @Published var isConnected: Bool = false
    @Published var lastError: String?

    init(baseURLString: String = "http://127.0.0.1:47821") {
        self.baseURL = URL(string: baseURLString)!
    }

    func ensureDaemonRunning() async {
        if await checkHealth() {
            isConnected = true
            await refreshAll()
            return
        }

        // Locate engram binary (inside app bundle, workspace target, or PATH)
        let candidates = [
            Bundle.main.resourceURL?.appendingPathComponent("engram").path,
            "/Users/amartyasingh/Documents/projects/engram/target/release/engram",
            "/Users/amartyasingh/Documents/projects/engram/target/debug/engram",
            "/usr/local/bin/engram",
            "/opt/homebrew/bin/engram"
        ].compactMap { $0 }

        guard let binPath = candidates.first(where: { FileManager.default.isExecutableFile(atPath: $0) }) else {
            lastError = "Engram daemon not running and `engram` binary not found. Run `engram daemon` in terminal."
            return
        }

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: binPath)
        proc.arguments = ["daemon"]
        proc.standardOutput = Pipe()
        proc.standardError = Pipe()
        do {
            try proc.run()
            daemonProcess = proc
            for _ in 0..<20 {
                try? await Task.sleep(nanoseconds: 150_000_000)
                if await checkHealth() {
                    isConnected = true
                    await refreshAll()
                    return
                }
            }
        } catch {
            lastError = "Failed to launch engram daemon: \(error.localizedDescription)"
        }
    }

    func stopManagedDaemon() {
        daemonProcess?.terminate()
        daemonProcess = nil
    }

    func checkHealth() async -> Bool {
        let url = baseURL.appendingPathComponent("api/health")
        do {
            let (_, resp) = try await URLSession.shared.data(from: url)
            return (resp as? HTTPURLResponse)?.statusCode == 200
        } catch {
            return false
        }
    }

    func refreshAll() async {
        async let s: () = fetchStatus()
        async let sc: () = fetchScan()
        async let c: () = fetchCaptures(query: "", space: nil)
        _ = await (s, sc, c)
    }

    func fetchStatus() async {
        do {
            let (data, _) = try await URLSession.shared.data(from: baseURL.appendingPathComponent("api/status"))
            status = try JSONDecoder().decode(DaemonStatus.self, from: data)
            isConnected = true
            lastError = nil
        } catch {
            isConnected = false
            lastError = error.localizedDescription
        }
    }

    func fetchScan() async {
        do {
            let (data, _) = try await URLSession.shared.data(from: baseURL.appendingPathComponent("api/scan"))
            scan = try JSONDecoder().decode(ScanReport.self, from: data)
        } catch {
            lastError = error.localizedDescription
        }
    }

    func fetchCaptures(query: String, space: String?) async {
        var comps = URLComponents(url: baseURL.appendingPathComponent(query.isEmpty ? "api/captures" : "api/search"), resolvingAgainstBaseURL: false)!
        var items: [URLQueryItem] = [URLQueryItem(name: "limit", value: "100")]
        if !query.isEmpty {
            items.append(URLQueryItem(name: "q", value: query))
        }
        if let space, !space.isEmpty, space != "all" {
            items.append(URLQueryItem(name: "space", value: space))
        }
        comps.queryItems = items

        do {
            let (data, _) = try await URLSession.shared.data(from: comps.url!)
            captures = try JSONDecoder().decode([SearchHit].self, from: data)
        } catch {
            lastError = error.localizedDescription
        }
    }

    func submitCapture(_ payload: CaptureRequestPayload) async throws -> CaptureItemResponse {
        var req = URLRequest(url: baseURL.appendingPathComponent("api/capture"))
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONEncoder().encode(payload)
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard let http = resp as? HTTPURLResponse, http.statusCode == 200 else {
            throw URLError(.badServerResponse)
        }
        let item = try JSONDecoder().decode(CaptureItemResponse.self, from: data)
        await refreshAll()
        return item
    }

    func triggerSync(passphrase: String?) async throws -> SyncCycleReport {
        var req = URLRequest(url: baseURL.appendingPathComponent("api/sync"))
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let body: [String: String?] = ["passphrase": passphrase]
        req.httpBody = try JSONEncoder().encode(body)
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard let http = resp as? HTTPURLResponse, http.statusCode == 200 else {
            throw URLError(.badServerResponse)
        }
        let rep = try JSONDecoder().decode(SyncCycleReport.self, from: data)
        await refreshAll()
        return rep
    }

    func mountSource(name: String, path: String) async {
        var req = URLRequest(url: baseURL.appendingPathComponent("api/mounts"))
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let body = ["name": name, "path": path, "kind": "skills_repo"]
        req.httpBody = try? JSONEncoder().encode(body)
        _ = try? await URLSession.shared.data(for: req)
        await refreshAll()
    }

    func registerMcp(harness: String) async {
        var req = URLRequest(url: baseURL.appendingPathComponent("api/harnesses/register-mcp"))
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONEncoder().encode(["harness": harness])
        _ = try? await URLSession.shared.data(for: req)
        await fetchScan()
    }
}
