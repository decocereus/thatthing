import Foundation

/// One login job owns both the authenticated MCP endpoint and its Cloudflare connector.
struct RemoteTunnel: Sendable {
    struct State: Equatable {
        var hostname = ""
        var configured = false
        var enabled = false
        var connected = false
        var endpoint: String { "https://\(hostname)/mcp" }
    }

    enum Failure: LocalizedError {
        case hostname, connector, missing, service, unavailable
        var errorDescription: String? {
            switch self {
            case .hostname: "Enter a public hostname without a path, such as mcp.example.com."
            case .connector: "Paste the Cloudflare tunnel token, without the install command."
            case .missing: "The tunnel helper is missing. Use the packaged That Thing app."
            case .service: "Couldn’t update the background service. Check Login Items in System Settings."
            case .unavailable: "Remote access is unavailable in an isolated session."
            }
        }
    }

    let directory: URL
    let resources: URL
    let agents: URL
    var label = "app.thatthing.tunnel"
    private var domain: String { "gui/\(getuid())" }
    private var job: URL { agents.appendingPathComponent(label + ".plist") }
    private var bearer: URL { directory.appendingPathComponent("mcp.token") }
    private var connector: URL { directory.appendingPathComponent("connector.token") }
    private var hostFile: URL { directory.appendingPathComponent("hostname") }

    static func installed() throws -> Self {
        let env = ProcessInfo.processInfo.environment
        guard env["THATTHING_DEV_SPACE"] == nil, env["THATTHING_DAEMON_URL"] == nil, env["THATTHING_DEV_SNAPSHOT_DIR"] == nil,
            env["XCTestConfigurationFilePath"] == nil, let resources = Bundle.main.resourceURL
        else { throw Failure.unavailable }
        let library = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library")
        return Self(
            directory: library.appendingPathComponent("Application Support/ThatThing/tunnel"),
            resources: resources, agents: library.appendingPathComponent("LaunchAgents")
        )
    }

    static func validatedHost(_ input: String) throws -> String {
        let host = input.lowercased().trimmingCharacters(in: .whitespacesAndNewlines)
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        guard host.utf8.count <= 253, labels.count >= 2, labels.last?.allSatisfy(\.isLetter) == true,
            labels.allSatisfy({ part in
                (1...63).contains(part.count) && part.first != "-" && part.last != "-"
                    && part.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }
            })
        else { throw Failure.hostname }
        return host
    }

    func configure(hostname: String, token: String) throws {
        let host = try Self.validatedHost(hostname)
        let raw = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let data = Data(base64Encoded: raw),
            let payload = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
            let id = payload["t"] as? String, UUID(uuidString: id) != nil,
            let account = payload["a"] as? String, !account.isEmpty,
            let secret = payload["s"] as? String, !secret.isEmpty
        else { throw Failure.connector }
        guard !FileManager.default.fileExists(atPath: job.path) else { throw Failure.service }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try writePrivate(Data(host.utf8), to: hostFile)
        try writePrivate(Data(raw.utf8), to: connector)
        try rotate()
    }

    private func writePrivate(_ data: Data, to url: URL) throws {
        let temp = url.deletingLastPathComponent().appendingPathComponent(UUID().uuidString)
        guard FileManager.default.createFile(atPath: temp.path, contents: data, attributes: [.posixPermissions: 0o600]) else {
            throw CocoaError(.fileWriteUnknown)
        }
        guard rename(temp.path, url.path) == 0 else {
            try? FileManager.default.removeItem(at: temp)
            throw CocoaError(.fileWriteUnknown)
        }
    }

    func rotate() throws {
        var random = SystemRandomNumberGenerator()
        let value = (0..<32).map { _ in String(format: "%02x", UInt8.random(in: .min ... .max, using: &random)) }.joined()
        try writePrivate(Data("eng_mcp_\(value)\n".utf8), to: bearer)
    }

    func token() throws -> String {
        try String(contentsOf: bearer, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// MCP settings for a client that accepts JSON. Uses the shared token unless given a named client's token.
    func configuration(token named: String? = nil) throws -> String {
        let bearer = try named ?? token()
        let server =
            ["type": "http", "url": "https://\(try host())/mcp", "headers": ["Authorization": "Bearer \(bearer)"]] as [String: Any]
        let data = try JSONSerialization.data(
            withJSONObject: ["mcpServers": ["thatthing": server]], options: [.prettyPrinted, .withoutEscapingSlashes])
        return String(decoding: data, as: UTF8.self)
    }

    private func host() throws -> String {
        try Self.validatedHost(String(contentsOf: hostFile, encoding: .utf8))
    }

    func status() async -> State {
        guard let name = try? host(), FileManager.default.fileExists(atPath: connector.path),
            FileManager.default.fileExists(atPath: bearer.path)
        else { return State() }
        var state = State(hostname: name, configured: true, enabled: FileManager.default.fileExists(atPath: job.path))
        if state.enabled, let ready = URL(string: "http://127.0.0.1:53649/ready") {
            let request = URLRequest(url: ready, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 1)
            if let (_, response) = try? await URLSession.shared.data(for: request) {
                state.connected = (response as? HTTPURLResponse)?.statusCode == 200
            }
        }
        return state
    }

    func jobData() throws -> Data {
        let helper = resources.appendingPathComponent("thing-tunnel")
        let args = [helper.path, directory.path, try host()]
        let plist: [String: Any] = [
            "Label": label, "ProgramArguments": args, "RunAtLoad": true, "KeepAlive": true,
            "ThrottleInterval": 10, "Umask": 63,
        ]
        return try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
    }

    func enable() throws {
        let files = FileManager.default
        for name in ["thing-tunnel", "cloudflared"] where !files.isExecutableFile(atPath: resources.appendingPathComponent(name).path) {
            throw Failure.missing
        }
        guard files.fileExists(atPath: connector.path), files.fileExists(atPath: bearer.path) else { throw Failure.connector }
        let data = try jobData()
        try files.createDirectory(at: agents, withIntermediateDirectories: true)
        if try launch(["print", "\(domain)/\(label)"]) {
            if (try? Data(contentsOf: job)) == data { return }
            try disable()
        }
        try writePrivate(data, to: job)
        guard try launch(["bootstrap", domain, job.path]) else {
            try? files.removeItem(at: job)
            throw Failure.service
        }
    }

    func disable() throws {
        let target = "\(domain)/\(label)"
        if try launch(["print", target]), try !launch(["bootout", target]) { throw Failure.service }
        if FileManager.default.fileExists(atPath: job.path) { try FileManager.default.removeItem(at: job) }
    }

    private func launch(_ arguments: [String]) throws -> Bool {
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/bin/launchctl")
        task.arguments = arguments
        task.standardOutput = FileHandle.nullDevice
        task.standardError = FileHandle.nullDevice
        try task.run()
        let timeout = DispatchWorkItem { if task.isRunning { task.terminate() } }
        DispatchQueue.global().asyncAfter(deadline: .now() + 8, execute: timeout)
        defer { timeout.cancel() }
        task.waitUntilExit()
        if task.terminationReason != .exit { throw Failure.service }
        return task.terminationStatus == 0
    }
}
