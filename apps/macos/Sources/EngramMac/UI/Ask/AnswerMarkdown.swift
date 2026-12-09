import SwiftUI

/// A block of an agent's answer. Agents write Markdown; the answer view lays out each block
/// with its own type, spacing and indent instead of flattening everything into one run of text.
enum AnswerBlock: Equatable {
    case heading(level: Int, text: String)
    case paragraph(String)
    case list([AnswerListItem])
    case quote(String)
    case code(language: String?, text: String)
    case table([[String]])
    case rule
}

struct AnswerListItem: Equatable {
    let level: Int
    /// "1." for ordered items, nil for bullets.
    let number: String?
    var text: String
}

enum AnswerParser {
    /// Splits Markdown into blocks. An unclosed code fence (mid-stream) runs to the end.
    static func blocks(_ source: String) -> [AnswerBlock] {
        var out: [AnswerBlock] = []
        var paragraph: [String] = []
        var quote: [String] = []
        var items: [AnswerListItem] = []
        var indents: [Int] = []
        var table: [[String]] = []
        var code: (language: String?, lines: [String])?

        func flush() {
            if !paragraph.isEmpty {
                out.append(.paragraph(paragraph.joined(separator: "\n")))
                paragraph = []
            }
            if !quote.isEmpty {
                out.append(.quote(quote.joined(separator: "\n")))
                quote = []
            }
            if !items.isEmpty {
                out.append(.list(items))
                items = []
                indents = []
            }
            if !table.isEmpty {
                out.append(.table(table))
                table = []
            }
        }

        let lines = source.components(separatedBy: "\n")
        var i = 0
        while i < lines.count {
            let raw = lines[i]
            let rawTrimmed = raw.trimmingCharacters(in: .whitespaces)

            if let open = code {
                if rawTrimmed.hasPrefix("```") {
                    out.append(.code(language: open.language, text: open.lines.joined(separator: "\n")))
                    code = nil
                } else {
                    // Preserve raw tabs and leading whitespace verbatim inside fenced code.
                    code?.lines.append(raw)
                }
                i += 1
                continue
            }

            let line = raw.replacingOccurrences(of: "\t", with: "    ")
            let trimmed = line.trimmingCharacters(in: .whitespaces)

            if trimmed.hasPrefix("```") {
                flush()
                let language = trimmed.dropFirst(3).trimmingCharacters(in: .whitespaces)
                code = (language.isEmpty ? nil : language, [])
                i += 1
                continue
            }
            if trimmed.isEmpty {
                flush()
                i += 1
                continue
            }
            if let match = trimmed.wholeMatch(of: #/(#{1,6})\s+(.+?)\s*#*/#) {
                flush()
                out.append(.heading(level: match.output.1.count, text: String(match.output.2)))
                i += 1
                continue
            }
            if isRule(trimmed) {
                flush()
                out.append(.rule)
                i += 1
                continue
            }
            if trimmed.hasPrefix(">") {
                if quote.isEmpty { flush() }
                quote.append(trimmed.dropFirst().trimmingCharacters(in: .whitespaces))
                i += 1
                continue
            }
            if !table.isEmpty, let cells = parseTableRow(trimmed) {
                if !isTableDelimiter(cells) { table.append(cells) }
                i += 1
                continue
            }
            if table.isEmpty, i + 1 < lines.count,
                let header = parseTableRow(trimmed),
                let delim = parseTableRow(lines[i + 1].trimmingCharacters(in: .whitespaces)),
                isTableDelimiter(delim)
            {
                flush()
                table.append(header)
                i += 2
                continue
            }
            if let match = line.wholeMatch(of: #/(\s*)([-*+•]|\d{1,3}[.)])\s+(.*)/#) {
                if items.isEmpty { flush() }
                let indent = match.output.1.count
                while let last = indents.last, indent < last { indents.removeLast() }
                if indents.isEmpty || indent > indents.last! { indents.append(indent) }
                let marker = String(match.output.2)
                let number = marker.first?.isNumber == true ? String(marker.dropLast()) + "." : nil
                items.append(AnswerListItem(level: min(indents.count - 1, 3), number: number, text: String(match.output.3)))
                i += 1
                continue
            }
            // An indented line under a list item continues that item.
            if !items.isEmpty, line.hasPrefix("  ") {
                items[items.count - 1].text += "\n" + trimmed
                i += 1
                continue
            }
            if !quote.isEmpty || !items.isEmpty || !table.isEmpty { flush() }
            paragraph.append(trimmed)
            i += 1
        }
        flush()
        if let open = code { out.append(.code(language: open.language, text: open.lines.joined(separator: "\n"))) }
        return out
    }

    /// Splits a Markdown table row on unescaped `|`, with or without leading/trailing pipes,
    /// turning `\|` inside a cell into a literal `|`.
    private static func parseTableRow(_ trimmed: String) -> [String]? {
        var cells: [String] = []
        var current = ""
        var escaped = false
        var sawUnescapedPipe = false
        for ch in trimmed {
            if escaped {
                if ch == "|" {
                    current.append("|")
                } else {
                    current.append("\\")
                    current.append(ch)
                }
                escaped = false
            } else if ch == "\\" {
                escaped = true
            } else if ch == "|" {
                sawUnescapedPipe = true
                cells.append(current)
                current = ""
            } else {
                current.append(ch)
            }
        }
        if escaped { current.append("\\") }
        guard sawUnescapedPipe else { return nil }
        cells.append(current)
        if trimmed.hasPrefix("|"), !cells.isEmpty { cells.removeFirst() }
        if !cells.isEmpty, cells.last?.isEmpty == true, trimmed.hasSuffix("|") { cells.removeLast() }
        let cleaned = cells.map { $0.trimmingCharacters(in: .whitespaces) }
        return cleaned.isEmpty ? nil : cleaned
    }

    private static func isTableDelimiter(_ cells: [String]) -> Bool {
        !cells.isEmpty && cells.allSatisfy { $0.wholeMatch(of: #/:?-{2,}:?/#) != nil }
    }

    private static func isRule(_ s: String) -> Bool {
        let chars = s.filter { $0 != " " }
        guard chars.count >= 3, let first = chars.first, "-*_".contains(first) else { return false }
        return chars.allSatisfy { $0 == first }
    }
}

/// Inline Markdown (bold, italic, code, links) plus `[n]` citations as raised, clickable badges.
/// A citation is a link to `engram-cite://n`; the answer view opens that save.
enum AnswerInline {
    enum Family { case geist, bricolage }
    static let citeScheme = "engram-cite"

    static func attributed(
        _ text: String, size: CGFloat, weight: CGFloat = 400, color: Color = Palette.text, family: Family = .geist
    ) -> AttributedString {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace,
            failurePolicy: .returnPartiallyParsedIfPossible
        )
        let source = linkCitations(text)
        var a = (try? AttributedString(markdown: source, options: options)) ?? AttributedString(text)
        for run in a.runs {
            let range = run.range
            let intent = run.inlinePresentationIntent ?? []
            let bold = intent.contains(.stronglyEmphasized)
            let w = bold ? max(weight, 600) : weight
            var font = family == .bricolage ? Typeface.bricolage(size, weight: w) : Typeface.geist(size, weight: w)
            if intent.contains(.emphasized) { font = font.italic() }
            a[range].font = font
            a[range].foregroundColor = color
            if intent.contains(.strikethrough) { a[range].strikethroughStyle = .single }
            if intent.contains(.code) {
                a[range].font = .system(size: size - 1.5, design: .monospaced)
                a[range].foregroundColor = Palette.text
                a[range].backgroundColor = Palette.raised
            }
            if let link = run.link {
                if link.scheme == citeScheme {
                    a[range].font = Typeface.geist((size * 0.7).rounded(), weight: 600)
                    a[range].foregroundColor = Palette.text
                    a[range].backgroundColor = Palette.raised
                    a[range].baselineOffset = size * 0.3
                } else {
                    a[range].underlineStyle = Text.LineStyle(pattern: .solid, color: Palette.text3)
                }
            }
        }
        return a
    }

    /// `[3]` becomes `[ 3 ](engram-cite://3)`, outside inline code and not when it is already a link.
    private static func linkCitations(_ text: String) -> String {
        guard text.contains("[") else { return text }
        return text.split(separator: "`", omittingEmptySubsequences: false).enumerated().map { index, part in
            guard index.isMultiple(of: 2) else { return String(part) }
            return String(part).replacing(#/\[(\d{1,2})\](?!\()/#) { m in
                "\u{200A}[\u{2009}\(m.output.1)\u{2009}](\(citeScheme)://\(m.output.1))"
            }
        }.joined(separator: "`")
    }
}

/// The answer laid out block by block, in primary text at a reading size.
struct AnswerMarkdown: View, Equatable {
    let text: String
    static let size: CGFloat = 15
    static let lineSpacing: CGFloat = 6

    static func == (lhs: Self, rhs: Self) -> Bool { lhs.text == rhs.text }

    var body: some View {
        let blocks = AnswerParser.blocks(text)
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { index, block in
                view(for: block)
                    .padding(.top, index == 0 ? 0 : spacing(after: blocks[index - 1], before: block))
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .tint(Palette.text)
    }

    private func spacing(after previous: AnswerBlock, before block: AnswerBlock) -> CGFloat {
        if case .heading(let level, _) = block { return level <= 2 ? 24 : 18 }
        if case .heading = previous { return 8 }
        if case .rule = block { return 18 }
        if case .rule = previous { return 18 }
        return 14
    }

    @ViewBuilder private func view(for block: AnswerBlock) -> some View {
        switch block {
        case .heading(let level, let text):
            heading(level: level, text: text)
        case .paragraph(let text):
            prose(text)
        case .list(let items):
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                    ListRow(item: item)
                }
            }
        case .quote(let text):
            prose(text, color: Palette.text2)
                .padding(.leading, 14)
                .overlay(alignment: .leading) { Capsule().fill(Palette.line2).frame(width: 2) }
        case .code(let language, let text):
            CodeBlock(language: language, code: text)
        case .table(let rows):
            AnswerTable(rows: rows)
        case .rule:
            Rectangle().fill(Palette.line).frame(height: 1)
        }
    }

    private func heading(level: Int, text: String) -> some View {
        let size: CGFloat =
            switch level {
            case 1: 20
            case 2: 17.5
            case 3: 15.5
            default: 15
            }
        return Group {
            if level <= 2 {
                Text(AnswerInline.attributed(text, size: size, weight: 500, family: .bricolage))
                    .tracking(-0.02 * size)
            } else {
                Text(AnswerInline.attributed(text, size: size, weight: 600)).tracking(-0.011 * size)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityAddTraits(.isHeader)
    }

    private func prose(_ text: String, color: Color = Palette.text) -> some View {
        Text(AnswerInline.attributed(text, size: Self.size, color: color))
            .tracking(-0.011 * Self.size)
            .lineSpacing(Self.lineSpacing)
            .frame(maxWidth: .infinity, alignment: .leading)
            .fixedSize(horizontal: false, vertical: true)
    }
}

private struct ListRow: View {
    let item: AnswerListItem

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Group {
                if let number = item.number {
                    Text(number)
                        .font(Typeface.geist(AnswerMarkdown.size, weight: 500))
                        .foregroundStyle(Palette.text2)
                        .monospacedDigit()
                } else {
                    Text(item.level.isMultiple(of: 2) ? "•" : "◦")
                        .font(Typeface.geist(AnswerMarkdown.size))
                        .foregroundStyle(Palette.text3)
                }
            }
            .frame(width: item.number == nil ? 12 : 22, alignment: item.number == nil ? .center : .trailing)

            Text(AnswerInline.attributed(item.text, size: AnswerMarkdown.size))
                .tracking(-0.011 * AnswerMarkdown.size)
                .lineSpacing(AnswerMarkdown.lineSpacing)
                .frame(maxWidth: .infinity, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.leading, CGFloat(item.level) * 22)
    }
}

/// A fenced code block: language and Copy on a hairline header, code that scrolls sideways.
private struct CodeBlock: View {
    let language: String?
    let code: String
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(language ?? "Code").textStyle(.small, Palette.text3)
                Spacer()
                Button {
                    Clipboard.copy(code)
                    withAnimation(Motion.shift) { copied = true }
                    Task {
                        try? await Task.sleep(for: .seconds(1.4))
                        withAnimation(Motion.shift) { copied = false }
                    }
                } label: {
                    HStack(spacing: 4) {
                        if copied { IconView(.check, size: 12) }
                        Text(copied ? "Copied" : "Copy")
                    }
                    .textStyle(.small, copied ? Palette.text : Palette.text2)
                    .padding(.horizontal, 6)
                    .frame(height: 20)
                }
                .buttonStyle(PlainPressStyle())
                .hoverRow(radius: Radius.chip)
                .help("Copy code")
            }
            .padding(.leading, 12)
            .padding(.trailing, 6)
            .padding(.vertical, 5)
            .hairline(.bottom)

            ScrollView(.horizontal) {
                Text(code)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(Palette.text)
                    .lineSpacing(3)
                    .textSelection(.enabled)
                    .fixedSize()
                    .padding(12)
            }
            .scrollIndicators(.automatic)
        }
        .ringed(Palette.panel, radius: Radius.control, ring: Palette.line)
    }
}

/// A Markdown table: bold header, hairlines between rows, cells that wrap.
private struct AnswerTable: View {
    let rows: [[String]]

    var body: some View {
        let width = rows.map(\.count).max() ?? 0
        Grid(alignment: .leading, horizontalSpacing: 18, verticalSpacing: 0) {
            ForEach(Array(rows.enumerated()), id: \.offset) { index, row in
                if index > 0 {
                    Rectangle().fill(index == 1 ? Palette.line2 : Palette.line).frame(height: 1)
                }
                GridRow {
                    ForEach(0..<width, id: \.self) { column in
                        Text(AnswerInline.attributed(column < row.count ? row[column] : "", size: 13.5, weight: index == 0 ? 600 : 400))
                            .lineSpacing(3)
                            .fixedSize(horizontal: false, vertical: true)
                            .padding(.vertical, 7)
                    }
                }
            }
        }
    }
}
