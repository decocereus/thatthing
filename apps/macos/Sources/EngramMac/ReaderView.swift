import AppKit
import SwiftUI

/// One block of a capture's body, parsed from Markdown-like text.
enum ReaderBlock {
    case heading(level: Int, text: String)
    case paragraph(String)
    case quote(String)
    case bullet(marker: String, text: String)
    case code(String)
    /// A transcript line such as `[00:12] So the first cut lands on the beat`.
    case transcript(stamp: String, seconds: Int, text: String)
    case rule
}

enum ReaderParser {
    /// Splits a body into blocks. Handles headings, quotes, lists, fenced code, rules,
    /// and timestamped transcript lines; everything else becomes paragraphs.
    static func parse(_ body: String) -> [ReaderBlock] {
        var blocks: [ReaderBlock] = []
        var paragraph: [String] = []
        var quote: [String] = []
        var code: [String]?

        func flush() {
            if !paragraph.isEmpty {
                blocks.append(.paragraph(paragraph.joined(separator: " ")))
                paragraph = []
            }
            if !quote.isEmpty {
                blocks.append(.quote(quote.joined(separator: " ")))
                quote = []
            }
        }

        for rawLine in body.components(separatedBy: .newlines) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)

            if line.hasPrefix("```") {
                if let lines = code {
                    blocks.append(.code(lines.joined(separator: "\n")))
                    code = nil
                } else {
                    flush()
                    code = []
                }
                continue
            }
            if code != nil {
                code?.append(rawLine)
                continue
            }
            if line.isEmpty {
                flush()
                continue
            }
            if let (stamp, seconds, text) = transcriptLine(line) {
                flush()
                blocks.append(.transcript(stamp: stamp, seconds: seconds, text: text))
                continue
            }
            if line.hasPrefix("#") {
                let level = line.prefix { $0 == "#" }.count
                let text = line.dropFirst(level)
                if level <= 6, text.hasPrefix(" ") {
                    flush()
                    blocks.append(.heading(level: level, text: text.trimmingCharacters(in: .whitespaces)))
                    continue
                }
            }
            if line == "---" || line == "***" || line == "___" {
                flush()
                blocks.append(.rule)
                continue
            }
            if line.hasPrefix(">") {
                if !paragraph.isEmpty { flush() }
                quote.append(line.dropFirst().trimmingCharacters(in: .whitespaces))
                continue
            }
            if let (marker, text) = listItem(line) {
                flush()
                blocks.append(.bullet(marker: marker, text: text))
                continue
            }
            if !quote.isEmpty { flush() }
            paragraph.append(line)
        }
        if let lines = code {
            blocks.append(.code(lines.joined(separator: "\n")))
        }
        flush()
        return blocks
    }

    /// Matches `[m:ss]`, `[mm:ss]`, and `[h:mm:ss]` at the start of a line, optionally bolded.
    private static func transcriptLine(_ line: String) -> (String, Int, String)? {
        var rest = Substring(line)
        if rest.hasPrefix("**[") { rest = rest.dropFirst(2) }
        guard rest.hasPrefix("["), let close = rest.firstIndex(of: "]") else { return nil }
        let stamp = rest[rest.index(after: rest.startIndex)..<close]
        let parts = stamp.split(separator: ":", omittingEmptySubsequences: false)
        guard (2...3).contains(parts.count), stamp.count <= 8,
              parts.allSatisfy({ !$0.isEmpty && $0.count <= 2 && $0.allSatisfy(\.isNumber) })
        else { return nil }
        let seconds = parts.reduce(0) { $0 * 60 + (Int($1) ?? 0) }
        var text = rest[rest.index(after: close)...]
        if text.hasPrefix("**") { text = text.dropFirst(2) }
        return (String(stamp), seconds, text.trimmingCharacters(in: .whitespaces))
    }

    private static func listItem(_ line: String) -> (String, String)? {
        for prefix in ["- ", "* ", "+ "] where line.hasPrefix(prefix) {
            return ("•", String(line.dropFirst(2)))
        }
        let digits = line.prefix { $0.isNumber }
        if !digits.isEmpty, digits.count <= 3 {
            let rest = line.dropFirst(digits.count)
            if rest.hasPrefix(". ") || rest.hasPrefix(") ") {
                return ("\(digits).", String(rest.dropFirst(2)))
            }
        }
        return nil
    }
}

/// Renders a capture body for reading. Rows are lazy, so long transcripts stay fast.
struct ReaderView: View {
    let blocks: [ReaderBlock]
    /// For videos: opens the source at a transcript timestamp.
    var onSeek: ((Int) -> Void)?

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { index, block in
                row(block, isFirst: index == 0)
            }
        }
        .textSelection(.enabled)
    }

    @ViewBuilder
    private func row(_ block: ReaderBlock, isFirst: Bool) -> some View {
        switch block {
        case .heading(let level, let text):
            Text(inline(text))
                .font(.system(size: level == 1 ? 19 : (level == 2 ? 16.5 : 14.5), weight: .semibold))
                .padding(.top, isFirst ? 0 : (level <= 2 ? 18 : 10))
                .padding(.bottom, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
        case .paragraph(let text):
            Text(inline(text))
                .font(.system(size: 14.5))
                .lineSpacing(6)
                .foregroundStyle(.primary.opacity(0.88))
                .padding(.bottom, 14)
                .frame(maxWidth: .infinity, alignment: .leading)
        case .quote(let text):
            HStack(alignment: .top, spacing: 10) {
                Capsule().fill(Color.primary.opacity(0.18)).frame(width: 2.5)
                Text(inline(text))
                    .font(.system(size: 14.5, design: .serif).italic())
                    .lineSpacing(6)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .fixedSize(horizontal: false, vertical: true)
            .padding(.bottom, 14)
        case .bullet(let marker, let text):
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(marker)
                    .font(.system(size: 14.5).monospacedDigit())
                    .foregroundStyle(.tertiary)
                    .frame(minWidth: 14, alignment: .trailing)
                Text(inline(text))
                    .font(.system(size: 14.5))
                    .lineSpacing(6)
                    .foregroundStyle(.primary.opacity(0.88))
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.bottom, 8)
        case .code(let text):
            Text(text)
                .font(.system(size: 12.5, design: .monospaced))
                .lineSpacing(4)
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .padding(.bottom, 14)
        case .transcript(let stamp, let seconds, let text):
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                TimestampBadge(stamp: stamp, action: onSeek.map { seek in { seek(seconds) } })
                Text(inline(text))
                    .font(.system(size: 14.5))
                    .lineSpacing(6)
                    .foregroundStyle(.primary.opacity(0.88))
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.bottom, 10)
        case .rule:
            Theme.hairline.frame(height: 1).padding(.vertical, 14)
        }
    }

    /// Inline Markdown: emphasis, code spans, and links.
    private func inline(_ text: String) -> AttributedString {
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
    }
}

private struct TimestampBadge: View {
    let stamp: String
    let action: (() -> Void)?

    @State private var isHovered = false

    var body: some View {
        let badge = Text(stamp)
            .font(.system(size: 11.5, weight: .medium, design: .monospaced))
            .foregroundStyle(isHovered ? .primary : .secondary)
            .padding(.horizontal, 6)
            .padding(.vertical, 2.5)
            .frame(minWidth: 46)
            .background(
                Color.primary.opacity(isHovered ? 0.12 : 0.055),
                in: RoundedRectangle(cornerRadius: 5, style: .continuous)
            )

        if let action {
            Button(action: action) { badge }
                .buttonStyle(.plain)
                .onHover { isHovered = $0 }
                .help("Open the video at \(stamp)")
        } else {
            badge
        }
    }
}
