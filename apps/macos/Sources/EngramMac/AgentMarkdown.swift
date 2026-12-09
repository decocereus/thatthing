import Foundation

/// Builds the Markdown that "Copy for Agent" puts on the clipboard, shaped so it can be
/// pasted into any chat and understood without further context.
enum AgentMarkdown {
    /// A short block for a search result: title, intent, source, and the matching snippet.
    static func block(for hit: SearchHit) -> String {
        var lines = header(for: hit)
        let excerpt = hit.snippet.isEmpty ? (hit.summary ?? "") : hit.snippet
        if !excerpt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            lines.append("")
            lines.append(excerpt.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        return lines.joined(separator: "\n") + "\n"
    }

    private static func header(for capture: any CaptureDescribing) -> [String] {
        var lines = ["## \(capture.displayTitle)"]
        if capture.hasIntent {
            lines += ["", "> **Why I saved this:** \(capture.intent.trimmingCharacters(in: .whitespacesAndNewlines))"]
        }
        lines.append("")
        if let url = capture.sourceURL {
            lines.append("- **Source:** \(url)")
        }
        var kindLine = "- **Type:** \(capture.kind.singular)"
        if let duration = capture.durationSecs {
            kindLine += " (\(Format.duration(duration)))"
        }
        lines.append(kindLine)
        if let author = capture.author {
            lines.append("- **Author:** \(author)")
        }
        lines.append("- **Space:** \(capture.space)")
        if !capture.tags.isEmpty {
            lines.append("- **Tags:** " + capture.tags.map { "#\($0)" }.joined(separator: " "))
        }
        if let date = Format.date(capture.capturedAt) {
            lines.append("- **Captured:** \(date.formatted(date: .abbreviated, time: .omitted))")
        }
        return lines
    }
}
