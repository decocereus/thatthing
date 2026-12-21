import Foundation

struct RemoteVaultConnection: Equatable {
    let url: URL
    let token: String
    let deviceName: String?

    var hostLabel: String {
        url.host ?? url.absoluteString
    }

    static var configURL: URL {
        if let override = ProcessInfo.processInfo.environment["THATTHING_REMOTE_CONFIG"]?
            .trimmingCharacters(in: .whitespacesAndNewlines),
            !override.isEmpty
        {
            return URL(fileURLWithPath: override)
        }
        return FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".config/thatthing/remote.toml")
    }

    static func loadActive() -> RemoteVaultConnection? {
        let env = ProcessInfo.processInfo.environment
        if env["THATTHING_DEV_SNAPSHOT_DIR"] != nil { return nil }
        if let rawURL = env["THATTHING_DAEMON_URL"]?.trimmingCharacters(in: .whitespacesAndNewlines),
            !rawURL.isEmpty,
            let url = URL(string: rawURL.trimmingCharacters(in: CharacterSet(charactersIn: "/")))
        {
            let token = env["THATTHING_DAEMON_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let isLoopback = ["127.0.0.1", "localhost", "::1"].contains(url.host?.lowercased() ?? "")
            if !isLoopback || !token.isEmpty {
                return RemoteVaultConnection(url: url, token: token, deviceName: Host.current().localizedName)
            }
        }
        guard let raw = try? String(contentsOf: configURL, encoding: .utf8) else { return nil }
        return parseTOML(raw)
    }

    static func parseTOML(_ raw: String) -> RemoteVaultConnection? {
        var enabled = false
        var urlStr = ""
        var token = ""
        var deviceName: String?
        for rawLine in raw.split(whereSeparator: \.isNewline) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            if line.isEmpty || line.hasPrefix("#") { continue }
            guard let eq = line.firstIndex(of: "=") else { continue }
            let key = line[..<eq].trimmingCharacters(in: .whitespaces)
            let val = line[line.index(after: eq)...].trimmingCharacters(in: .whitespaces)
            switch key {
            case "enabled":
                enabled = (val == "true")
            case "url":
                urlStr = unquoteTOML(val)
            case "token":
                token = unquoteTOML(val)
            case "device_name":
                let parsed = unquoteTOML(val)
                if !parsed.isEmpty { deviceName = parsed }
            default:
                break
            }
        }
        guard enabled,
            let url = URL(string: urlStr.trimmingCharacters(in: CharacterSet(charactersIn: "/"))),
            let scheme = url.scheme?.lowercased(),
            scheme == "http" || scheme == "https"
        else { return nil }
        return RemoteVaultConnection(url: url, token: token, deviceName: deviceName)
    }

    static func save(_ conn: RemoteVaultConnection) throws {
        let dir = configURL.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dir.path)
        let cleanURL = conn.url.absoluteString.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        var lines = [
            "enabled = true",
            "url = \(quoteTOML(cleanURL))",
            "token = \(quoteTOML(conn.token.trimmingCharacters(in: .whitespacesAndNewlines)))",
        ]
        if let name = conn.deviceName?.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty {
            lines.append("device_name = \(quoteTOML(name))")
        }
        let content = lines.joined(separator: "\n") + "\n"
        try content.write(to: configURL, atomically: true, encoding: .utf8)
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: configURL.path)
    }

    static func clear() throws {
        if FileManager.default.fileExists(atPath: configURL.path) {
            try FileManager.default.removeItem(at: configURL)
        }
    }

    private static func unquoteTOML(_ raw: String) -> String {
        guard raw.count >= 2, raw.hasPrefix("\""), raw.hasSuffix("\"") else { return raw }
        let inner = String(raw.dropFirst().dropLast())
        return
            inner
            .replacingOccurrences(of: "\\\"", with: "\"")
            .replacingOccurrences(of: "\\\\", with: "\\")
    }

    private static func quoteTOML(_ raw: String) -> String {
        let escaped =
            raw
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
        return "\"\(escaped)\""
    }
}
