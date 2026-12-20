import AppKit
import SwiftUI
import UniformTypeIdentifiers

extension NSColor {
    convenience init(hex: UInt32, alpha: CGFloat = 1) {
        self.init(
            srgbRed: CGFloat((hex >> 16) & 0xFF) / 255,
            green: CGFloat((hex >> 8) & 0xFF) / 255,
            blue: CGFloat(hex & 0xFF) / 255,
            alpha: alpha
        )
    }
}

enum CaptureKind: String, CaseIterable, Identifiable {
    case video, article, tweet, link, screenshot, note

    var id: String { rawValue }

    init(raw: String) {
        switch raw.lowercased() {
        case "video", "youtube": self = .video
        case "article", "post", "blog", "paper": self = .article
        case "tweet", "x", "thread": self = .tweet
        case "screenshot", "image", "photo": self = .screenshot
        case "note", "text", "snippet", "quote": self = .note
        default: self = .link
        }
    }

    var apiValue: String { rawValue }

    var singular: String {
        switch self {
        case .video: "Video"
        case .article: "Article"
        case .tweet: "Tweet"
        case .link: "Link"
        case .screenshot: "Screenshot"
        case .note: "Note"
        }
    }
}

enum Format {
    private static let isoFractional: ISO8601DateFormatter = {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter
    }()

    private static let iso = ISO8601DateFormatter()

    static func date(_ raw: String) -> Date? {
        isoFractional.date(from: raw) ?? iso.date(from: raw)
    }

    static func duration(_ seconds: Int) -> String {
        let s = max(0, seconds)
        let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60)
        return h > 0
            ? String(format: "%d:%02d:%02d", h, m, sec)
            : String(format: "%d:%02d", m, sec)
    }

    static func readingTime(words: Int) -> String {
        "\(max(1, Int((Double(words) / 230).rounded()))) min read"
    }

    static func host(_ url: String?) -> String? {
        guard let url, let host = URL(string: url)?.host else { return nil }
        return host.hasPrefix("www.") ? String(host.dropFirst(4)) : host
    }

    static func titleCase(slug: String) -> String {
        slug.split(whereSeparator: { $0 == "-" || $0 == "_" })
            .map { $0.prefix(1).uppercased() + $0.dropFirst() }
            .joined(separator: " ")
    }

    static func displayPath(_ path: String) -> String {
        let home = NSHomeDirectory()
        return path.hasPrefix(home) ? "~" + path.dropFirst(home.count) : path
    }
}

enum Clipboard {
    static func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
}

/// Opening a file needs no Automation permission, unlike scripting Terminal.
enum TerminalLauncher {
    @discardableResult
    static func launch(command: String) -> Bool {
        guard !DevSpace.isOn else { return false }
        let fm = FileManager.default
        let url = fm.temporaryDirectory.appendingPathComponent("thatthing-handoff-\(UUID().uuidString).command")
        let script = "#!/bin/sh\nrm -f -- \"$0\"\n\(command)\n"
        guard fm.createFile(atPath: url.path, contents: Data(script.utf8), attributes: [.posixPermissions: 0o700]) else {
            return false
        }
        guard NSWorkspace.shared.open(url) else {
            try? fm.removeItem(at: url)
            return false
        }
        return true
    }
}

@MainActor
final class ImageCache {
    static let shared = ImageCache()
    private let cache = NSCache<NSURL, NSImage>()
    private var inFlight: [URL: Task<NSImage?, Never>] = [:]
    private var remoteHost: String?
    private var remoteBearer: String?

    private init() {
        cache.countLimit = 300
        cache.totalCostLimit = 64 * 1024 * 1024
    }

    func setRemoteAuth(host: String?, bearer: String?) {
        remoteHost = host?.lowercased()
        remoteBearer = bearer
    }

    func request(for url: URL, timeout: TimeInterval = 20) -> URLRequest {
        var req = URLRequest(url: url)
        req.timeoutInterval = timeout
        if let remoteHost,
            let remoteBearer,
            !remoteBearer.isEmpty,
            url.host?.lowercased() == remoteHost
        {
            req.setValue("Bearer \(remoteBearer)", forHTTPHeaderField: "Authorization")
        }
        return req
    }

    func cached(_ url: URL) -> NSImage? {
        cache.object(forKey: url as NSURL)
    }

    func load(_ url: URL) async -> NSImage? {
        if let hit = cached(url) { return hit }
        if let existing = inFlight[url] { return await existing.value }
        let request = self.request(for: url)
        let task = Task<NSImage?, Never> {
            guard let (data, response) = try? await URLSession.shared.data(for: request),
                (response as? HTTPURLResponse)?.statusCode ?? 200 < 400,
                let image = NSImage(data: data)
            else { return nil }
            let cost = max(data.count, Int(image.size.width * image.size.height * 4))
            cache.setObject(image, forKey: url as NSURL, cost: cost)
            return image
        }
        inFlight[url] = task
        let image = await task.value
        inFlight.removeValue(forKey: url)
        return image
    }
}

struct CachedImage<Placeholder: View>: View {
    let url: URL?
    var contentMode: ContentMode = .fill
    @ViewBuilder var placeholder: () -> Placeholder

    @State private var image: NSImage?

    var body: some View {
        ZStack {
            if let image {
                Image(nsImage: image)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: contentMode)
                    .transition(.opacity)
            } else {
                placeholder()
            }
        }
        .task(id: url) {
            guard let url else {
                image = nil
                return
            }
            if let hit = ImageCache.shared.cached(url) {
                image = hit
                return
            }
            image = nil
            let loaded = await ImageCache.shared.load(url)
            guard !Task.isCancelled else { return }
            withAnimation(.easeOut(duration: 0.18)) { image = loaded }
        }
    }
}

struct AgentInfo: Identifiable, Equatable {
    let slug: String
    let name: String
    let bridgeID: String?

    var id: String { slug }

    init(slug: String, name: String, bridgeID: String? = nil) {
        self.slug = slug
        self.name = name
        self.bridgeID = bridgeID
    }
}

enum AgentCatalog {
    static let supported: [AgentInfo] = [
        AgentInfo(slug: "claude-desktop", name: "Claude Desktop"),
        AgentInfo(slug: "claude-code", name: "Claude Code", bridgeID: "claude"),
        AgentInfo(slug: "cursor", name: "Cursor"),
        AgentInfo(slug: "codex", name: "Codex", bridgeID: "codex"),
        AgentInfo(slug: "windsurf", name: "Windsurf"),
        AgentInfo(slug: "opencode", name: "OpenCode", bridgeID: "opencode"),
        AgentInfo(slug: "antigravity", name: "Antigravity"),
    ]

    static func info(forBridgeID bridgeID: String) -> AgentInfo? {
        supported.first { $0.bridgeID == bridgeID }
    }

    static func slug(fromName name: String) -> String {
        name.lowercased()
            .components(separatedBy: CharacterSet.alphanumerics.inverted)
            .filter { !$0.isEmpty }
            .joined(separator: "-")
    }

    private static let clientAliases = ["claudeai": "claude-desktop"]

    static func slug(forAgent raw: String) -> String? {
        let k = key(raw)
        guard !k.isEmpty else { return nil }
        if let alias = clientAliases.first(where: { k.hasPrefix($0.key) }) { return alias.value }
        return
            supported
            .sorted { key($0.slug).count > key($1.slug).count }
            .first { k.hasPrefix(key($0.slug)) }?
            .slug
    }

    static func displayName(agent raw: String) -> String? {
        let name = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name.lowercased() != "mcp" else { return nil }
        let slug = slug(forAgent: name)
        return supported.first { $0.slug == slug }?.name ?? name
    }

    static func key(_ slug: String) -> String {
        slug.lowercased().filter { $0.isLetter || $0.isNumber }
    }
}

enum DropCapture {
    static let acceptedTypes: [UTType] = [.fileURL, .url, .image, .plainText]

    static func context(
        from providers: [NSItemProvider], deliver: @escaping @MainActor (GrabbedContext) -> Void
    ) -> Bool {
        guard let provider = providers.first else { return false }

        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            _ = provider.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                let context: GrabbedContext
                if let png = ContextGrabber.imagePNG(fromFile: url) {
                    context = .image(png, sourceApp: "Dropped Image")
                } else if let text = try? String(contentsOf: url, encoding: .utf8), text.count < 200_000 {
                    context = .text(text, sourceApp: url.lastPathComponent)
                } else {
                    context = .text(url.path, sourceApp: "Dropped File")
                }
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
            _ = provider.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                let context = GrabbedContext.text(url.absoluteString, sourceApp: "Dropped Link")
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        if provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) {
            _ = provider.loadDataRepresentation(forTypeIdentifier: UTType.image.identifier) { data, _ in
                guard let data, let image = NSImage(data: data),
                    let png = ContextGrabber.pngData(from: image)
                else { return }
                let context = GrabbedContext.image(png, sourceApp: "Dropped Image")
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        if provider.canLoadObject(ofClass: String.self) {
            _ = provider.loadObject(ofClass: String.self) { text, _ in
                guard let text, !text.isEmpty else { return }
                let context = GrabbedContext.text(text, sourceApp: "Dropped Text")
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        return false
    }
}
