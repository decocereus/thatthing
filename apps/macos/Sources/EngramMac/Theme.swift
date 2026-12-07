import AppKit
import SwiftUI

// MARK: - Color tokens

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

extension Color {
    /// A color that resolves per appearance, including inside vibrant HUD panels.
    static func adaptive(
        light: UInt32, dark: UInt32, lightAlpha: CGFloat = 1, darkAlpha: CGFloat = 1
    ) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
                ? NSColor(hex: dark, alpha: darkAlpha)
                : NSColor(hex: light, alpha: lightAlpha)
        })
    }
}

enum Theme {
    /// The one accent. It marks the selected row, the intent, and keyboard focus, and nothing else.
    static let accent = Color.adaptive(light: 0x2A6FDB, dark: 0x5B9DFF)

    static let amber = Color.adaptive(light: 0xB26A00, dark: 0xE9B15A)
    static let success = Color.adaptive(light: 0x16874A, dark: 0x4CC97F)
    static let danger = Color.adaptive(light: 0xD1343A, dark: 0xFF6B6B)

    static let hairline = Color.adaptive(light: 0x000000, dark: 0xFFFFFF, lightAlpha: 0.09, darkAlpha: 0.075)
    static let subtleFill = Color.primary.opacity(0.05)
    static let hoverFill = Color.primary.opacity(0.07)
    static let selectedFill = Color.primary.opacity(0.07)

    static let streamBackground = Color.adaptive(light: 0xF7F7F8, dark: 0x141416)
    static let readerBackground = Color.adaptive(light: 0xFFFFFF, dark: 0x19191C)
    static let cardFill = Color.adaptive(light: 0xFFFFFF, dark: 0x1C1C1F)
    /// Text and icons drawn on a solid `Color.primary` button.
    static let onPrimary = Color.adaptive(light: 0xFFFFFF, dark: 0x141416)

    enum Metrics {
        /// The strip across the top of every column. Traffic lights and column toolbars share it.
        static let titlebarHeight: CGFloat = 40
        /// Room the traffic lights need when a column starts at the window's leading edge.
        static let trafficLightInset: CGFloat = 70
        static let sidebarWidth: CGFloat = 224
        static let streamWidth: ClosedRange<Double> = 340...440
        static let readerMinWidth: CGFloat = 400
    }

    enum Radius {
        static let card: CGFloat = 10
        static let row: CGFloat = 8
        static let thumbnail: CGFloat = 6
        static let control: CGFloat = 6
        static let hud: CGFloat = 16
    }

    /// The intent is the user's own words, so it gets its own typeface everywhere it appears.
    static func intentFont(size: CGFloat) -> Font {
        .system(size: size, design: .serif).italic()
    }

    /// A stable color per space, picked from the slug.
    static func spaceColor(_ slug: String) -> Color {
        let palette: [Color] = [
            .adaptive(light: 0x3E63DD, dark: 0x7C9BFF),
            .adaptive(light: 0x0D9488, dark: 0x2DD4BF),
            .adaptive(light: 0xC2410C, dark: 0xFB923C),
            .adaptive(light: 0x8E4EC6, dark: 0xC084FC),
            .adaptive(light: 0xBE185D, dark: 0xF472B6),
            .adaptive(light: 0x4D7C0F, dark: 0xA3E635),
        ]
        let hash = slug.unicodeScalars.reduce(5381) { ($0 &* 33) &+ Int($1.value) }
        return palette[abs(hash) % palette.count]
    }

    static func spaceSymbol(_ slug: String) -> String {
        let s = slug.lowercased()
        let table: [(String, String)] = [
            ("inbox", "tray"), ("video", "film"), ("edit", "film"), ("design", "paintpalette"),
            ("build", "hammer"), ("code", "chevron.left.forwardslash.chevron.right"),
            ("dev", "chevron.left.forwardslash.chevron.right"), ("agency", "briefcase"),
            ("work", "briefcase"), ("read", "book"), ("research", "magnifyingglass"),
            ("idea", "lightbulb"), ("write", "pencil.line"), ("market", "megaphone"),
            ("music", "music.note"), ("health", "heart"), ("money", "banknote"),
            ("finance", "banknote"), ("travel", "airplane"), ("recipe", "fork.knife"),
            ("ai", "sparkles"), ("learn", "graduationcap"),
        ]
        return table.first { s.contains($0.0) }?.1 ?? "square.stack.3d.up"
    }
}

// MARK: - Capture kinds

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

    var color: Color {
        switch self {
        case .video: .adaptive(light: 0xDC4A3D, dark: 0xFF7A6B)
        case .article: .adaptive(light: 0x3E63DD, dark: 0x7C9BFF)
        case .tweet: .adaptive(light: 0x0284C7, dark: 0x4CC3F5)
        case .link: .adaptive(light: 0x0D9488, dark: 0x2DD4BF)
        case .screenshot: .adaptive(light: 0x8E4EC6, dark: 0xC084FC)
        case .note: .adaptive(light: 0xB26A00, dark: 0xF7B955)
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

// MARK: - Formatting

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
