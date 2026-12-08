import AppKit
import SwiftUI
import UniformTypeIdentifiers

// Helpers kept from the first app: colours from hex, capture kinds, formatting,
// the clipboard, image loading, the agent catalog and drag-and-drop capture.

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

    /// The value sent to the daemon's `type` filter.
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

    var plural: String { singular + "s" }

    var symbol: String {
        switch self {
        case .video: "play.rectangle"
        case .article: "doc.text"
        case .tweet: "bubble.left"
        case .link: "link"
        case .screenshot: "camera.viewfinder"
        case .note: "note.text"
        }
    }


    /// What the body of this kind is called in the reader.
    var bodyLabel: String {
        switch self {
        case .video: "Transcript"
        case .article: "Article"
        case .tweet: "Post"
        case .link: "Page"
        case .screenshot: "Notes"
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

    /// `now`, `12m ago`, `2h ago`, `3d ago`, then a calendar date.
    static func relative(_ raw: String, now: Date = Date()) -> String {
        guard let date = date(raw) else { return "" }
        let seconds = now.timeIntervalSince(date)
        if seconds < 60 { return "now" }
        if seconds < 3600 { return "\(Int(seconds / 60))m ago" }
        if seconds < 86_400 { return "\(Int(seconds / 3600))h ago" }
        if seconds < 7 * 86_400 { return "\(Int(seconds / 86_400))d ago" }
        let sameYear = Calendar.current.isDate(date, equalTo: now, toGranularity: .year)
        return date.formatted(sameYear
            ? .dateTime.month(.abbreviated).day()
            : .dateTime.month(.abbreviated).day().year())
    }

    /// `Dec 4`, or `Dec 4, 2025` for another year.
    static func shortDate(_ raw: String, now: Date = Date()) -> String {
        guard let date = date(raw) else { return raw }
        let sameYear = Calendar.current.isDate(date, equalTo: now, toGranularity: .year)
        return date.formatted(sameYear
            ? .dateTime.month(.abbreviated).day()
            : .dateTime.month(.abbreviated).day().year())
    }

    static func fullDate(_ raw: String) -> String {
        guard let date = date(raw) else { return raw }
        return date.formatted(date: .abbreviated, time: .shortened)
    }

    /// `7:05` or `1:02:09`.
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

    static func wordCount(_ words: Int) -> String {
        "\(words.formatted()) words"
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

    static func byteCount(_ bytes: Int) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(bytes), countStyle: .file)
    }
}

enum Clipboard {
    static func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
}

/// Runs a shell command in a new Terminal window by opening a `.command` script that deletes
/// itself first. Opening a file needs no Automation permission, unlike scripting Terminal.
enum TerminalLauncher {
    /// `command` must already be shell-quoted (the daemon's `launch_command` is). Returns false
    /// when nothing was opened, including in test runs, which never open Terminal.
    @discardableResult
    static func launch(command: String) -> Bool {
        guard !DevSpace.isOn else { return false }
        let fm = FileManager.default
        let url = fm.temporaryDirectory.appendingPathComponent("engram-handoff-\(UUID().uuidString).command")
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

final class ImageCache {
    static let shared = ImageCache()
    private let cache = NSCache<NSURL, NSImage>()

    private init() {
        cache.countLimit = 300
    }

    func cached(_ url: URL) -> NSImage? {
        cache.object(forKey: url as NSURL)
    }

    func load(_ url: URL) async -> NSImage? {
        if let hit = cached(url) { return hit }
        var request = URLRequest(url: url)
        request.timeoutInterval = 20
        guard let (data, response) = try? await URLSession.shared.data(for: request),
              (response as? HTTPURLResponse)?.statusCode ?? 200 < 400,
              let image = NSImage(data: data)
        else { return nil }
        cache.setObject(image, forKey: url as NSURL)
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

struct AgentInfo: Identifiable {
    let slug: String
    let name: String
    let symbol: String
    let blurb: String

    var id: String { slug }
}

enum AgentCatalog {
    /// The agents shown even before the daemon has scanned for them.
    static let supported: [AgentInfo] = [
        AgentInfo(slug: "claude-desktop", name: "Claude Desktop", symbol: "macwindow", blurb: "Anthropic"),
        AgentInfo(slug: "claude-code", name: "Claude Code", symbol: "terminal.fill", blurb: "Anthropic"),
        AgentInfo(slug: "cursor", name: "Cursor", symbol: "cursorarrow.rays", blurb: "Anysphere"),
        AgentInfo(slug: "codex", name: "Codex", symbol: "chevron.left.forwardslash.chevron.right", blurb: "OpenAI"),
        AgentInfo(slug: "windsurf", name: "Windsurf", symbol: "wind", blurb: "Cognition"),
        AgentInfo(slug: "opencode", name: "OpenCode", symbol: "curlybraces", blurb: "Open source"),
        AgentInfo(slug: "antigravity", name: "Antigravity", symbol: "atom", blurb: "Google"),
    ]

    static func slug(fromName name: String) -> String {
        name.lowercased()
            .components(separatedBy: CharacterSet.alphanumerics.inverted)
            .filter { !$0.isEmpty }
            .joined(separator: "-")
    }

    /// MCP client names that don't start with their agent's slug.
    private static let clientAliases = ["claudeai": "claude-desktop"]

    /// The agent slug an MCP read was recorded under (`claude-code`, `codex-mcp-client`,
    /// `cursor-vscode`), or nil when it isn't one Engram knows.
    static func slug(forAgent raw: String) -> String? {
        let k = key(raw)
        guard !k.isEmpty else { return nil }
        if let alias = clientAliases.first(where: { k.hasPrefix($0.key) }) { return alias.value }
        return supported
            .sorted { key($0.slug).count > key($1.slug).count }
            .first { k.hasPrefix(key($0.slug)) }?
            .slug
    }

    /// A readable name for the agent an MCP read was recorded under. Nil when the client never
    /// named itself (recorded as `mcp`).
    static func displayName(agent raw: String) -> String? {
        let name = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name.lowercased() != "mcp" else { return nil }
        let slug = slug(forAgent: name)
        return supported.first { $0.slug == slug }?.name ?? name
    }

    /// Compares slugs without case or punctuation, so `ClaudeCode` matches `claude-code`.
    static func key(_ slug: String) -> String {
        slug.lowercased().filter { $0.isLetter || $0.isNumber }
    }
}

enum DropCapture {
    static let acceptedTypes: [UTType] = [.fileURL, .url, .image, .plainText]

    /// Returns true when the drop holds something capturable. `deliver` runs on the main actor.
    static func context(
        from providers: [NSItemProvider], deliver: @escaping @MainActor (GrabbedContext) -> Void
    ) -> Bool {
        guard let provider = providers.first else { return false }

        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            _ = provider.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                let context: GrabbedContext
                if let png = ContextGrabber.imagePNG(fromFile: url) {
                    context = .image(png, sourceApp: "Dropped Image", fromClipboard: false)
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
                let context = GrabbedContext.image(png, sourceApp: "Dropped Image", fromClipboard: false)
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
