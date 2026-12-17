import SwiftUI

struct MatchedPassage: View {
    let hit: SearchHit

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(hit.displayTitle).textStyle(.bodyMedium).lineLimit(1)
            if let anchor = hit.sourceAnchor {
                Text("\(anchor.label) · \(hit.snippet)")
                    .textStyle(.secondary, Palette.text2)
                    .lineLimit(2)
            } else if !hit.intent.isEmpty {
                Text(hit.intent).textStyle(.secondary, Palette.text2).lineLimit(1)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct PassageLink: View {
    let hit: SearchHit

    var body: some View {
        if let raw = hit.sourceAnchor?.url, let url = URL(string: raw),
            ["https", "http"].contains(url.scheme?.lowercased() ?? ""), url.host != nil
        {
            Link(destination: url) {
                Image(systemName: "arrow.up.right.square")
                    .foregroundStyle(Palette.text2)
                    .frame(width: 24, height: 24)
            }
            .accessibilityLabel("Open matched source for \(hit.displayTitle)")
            .help("Open matched source")
        }
    }
}
