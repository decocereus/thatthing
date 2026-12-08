import AppKit
import SwiftUI

/// Library: one tab per kind, a list on the left, the item card on the right.
struct LibraryView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @State private var items: [SearchHit] = []
    @State private var loaded = false
    @FocusState private var listFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            KindTabs(app: app, client: client)
            HStack(spacing: 0) {
                list
                    .frame(maxWidth: .infinity)
                ItemCard(app: app, client: client, captureID: app.selectedCaptureID)
                    .frame(width: 340)
                    .background(Palette.detail)
                    .hairline(.leading)
            }
        }
        .task(id: LoadKey(kind: app.libraryKind, revision: client.revision)) { await load() }
    }

    private struct LoadKey: Equatable { let kind: LibraryKind; let revision: Int }

    private var list: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(items) { hit in
                        LibraryRow(app: app, hit: hit, selected: hit.id == app.selectedCaptureID)
                            .id(hit.id)
                    }
                    if loaded && items.isEmpty {
                        Text(emptyText)
                            .textStyle(.body, Palette.text3)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(16)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
            }
            .scrollIndicators(.automatic)
            .focusable()
            .focusEffectDisabled()
            .focused($listFocused)
            .onKeyPress(.downArrow) { move(1, proxy); return .handled }
            .onKeyPress(.upArrow) { move(-1, proxy); return .handled }
            .onChange(of: app.selectedCaptureID) { _, id in
                if let id { withAnimation(Motion.shift) { proxy.scrollTo(id) } }
            }
        }
    }

    private var emptyText: String {
        switch app.libraryKind {
        case .all: "Nothing saved yet. Press ⌥Space anywhere to save a thought."
        default: "No \(app.libraryKind.title.lowercased()) yet."
        }
    }

    private func move(_ by: Int, _ proxy: ScrollViewProxy) {
        guard !items.isEmpty else { return }
        let i = items.firstIndex { $0.id == app.selectedCaptureID } ?? -1
        let next = items[max(0, min(items.count - 1, i + by))]
        app.selectedCaptureID = next.id
    }

    private func load() async {
        let kind = app.libraryKind
        var hits: [SearchHit] = []
        if kind.types.isEmpty {
            if kind == .all { hits = (try? await client.fetchCaptures(CaptureQuery(limit: 300))) ?? [] }
        } else {
            await withTaskGroup(of: [SearchHit].self) { group in
                for type in kind.types {
                    group.addTask { (try? await client.fetchCaptures(CaptureQuery(type: type, limit: 300))) ?? [] }
                }
                for await part in group { hits += part }
            }
            hits.sort { $0.capturedAt > $1.capturedAt }
        }
        guard kind == app.libraryKind else { return }
        items = hits
        loaded = true
        if app.selectedCaptureID == nil || (!hits.contains { $0.id == app.selectedCaptureID } && kind != .all) {
            app.selectedCaptureID = hits.first?.id
        }
    }
}

/// Underlined kind tabs with counts (.tabs).
private struct KindTabs: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient

    var body: some View {
        HStack(spacing: 18) {
            ForEach(LibraryKind.allCases) { kind in
                let on = kind == app.libraryKind
                Button {
                    app.libraryKind = kind
                    app.selectedCaptureID = nil
                } label: {
                    HStack(spacing: 6) {
                        Text(kind.title).font(Typeface.geist(12.5, weight: on ? 500 : 400))
                            .foregroundStyle(on ? Palette.text : Palette.text2)
                        Text(count(kind).formatted()).font(Typeface.geist(11.5)).foregroundStyle(Palette.text3)
                    }
                    .tracking(-0.011 * 12.5)
                    .frame(height: 38)
                    .overlay(alignment: .bottom) {
                        Rectangle().fill(on ? Palette.text : .clear).frame(height: 1.5)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(PlainPressStyle())
            }
            Spacer()
        }
        .padding(.horizontal, 16)
        .frame(height: 38)
        .hairline(.bottom)
    }

    private func count(_ kind: LibraryKind) -> Int {
        guard let status = client.status else { return 0 }
        if kind == .all { return status.captureCount }
        return kind.types.reduce(0) { $0 + (status.typeCounts[$1] ?? 0) }
    }
}

/// A list row (.li): kind icon, title over a one-line description, area chip.
private struct LibraryRow: View {
    @ObservedObject var app: AppModel
    let hit: SearchHit
    let selected: Bool
    @State private var hovering = false

    var body: some View {
        Button { app.selectedCaptureID = hit.id } label: {
            HStack(spacing: 10) {
                KindIcon(kind: LibraryKind(type: hit.type), size: 16).frame(width: 16)
                VStack(alignment: .leading, spacing: 1) {
                    Text(hit.displayTitle).textStyle(.bodyMedium).lineLimit(1)
                    Text(subtitle).textStyle(.label, Palette.text3).fontWeight(.regular).lineLimit(1)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                Chip(text: app.spaceName(hit.space))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 11)
            .background {
                RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                    .fill(selected || hovering ? Palette.hover : .clear)
                    .overlay {
                        if selected {
                            RoundedRectangle(cornerRadius: Radius.control, style: .continuous).strokeBorder(Palette.line, lineWidth: 1)
                        }
                    }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainPressStyle())
        .onHover { hovering = $0 }
        .contextMenu { CaptureMenu(app: app, hit: hit) }
    }

    private var subtitle: String {
        ItemText.subtitle(hit) + " · " + When.short(hit.capturedAt)
    }
}

/// Shared descriptions for rows and the card.
enum ItemText {
    /// "Essay · 8 min read", "youtube.com · 12:04", "UI Design", "Screenshot", "Note".
    static func subtitle(_ c: any CaptureDescribing) -> String {
        var parts: [String] = []
        switch LibraryKind(type: c.type) {
        case .videos:
            parts.append(c.author ?? c.displayDomain ?? "Video")
            if let d = c.durationSecs { parts.append(Format.duration(d)) }
        case .articles:
            parts.append(c.displayDomain ?? CaptureKind(raw: c.type).singular)
            if let w = c.wordCount, w > 0 { parts.append(Format.readingTime(words: w)) }
        case .images: parts.append(imageLabel(c) ?? "Screenshot")
        default: parts.append("Note")
        }
        return parts.joined(separator: " · ")
    }

    /// The small line above the card title: "Article · 8 min read", "Image · Receipt".
    static func kindLine(_ c: any CaptureDescribing) -> String {
        var parts = [LibraryKind(type: c.type).singular]
        if LibraryKind(type: c.type) == .images, let label = imageLabel(c) { parts.append(label) }
        if let w = c.wordCount, w > 0, LibraryKind(type: c.type) == .articles { parts.append(Format.readingTime(words: w)) }
        if let d = c.durationSecs { parts.append(Format.duration(d)) }
        return parts.joined(separator: " · ")
    }

    /// What Engram decided an image shows: `ui-design` reads "UI Design", `receipt` "Receipt".
    static func imageLabel(_ c: any CaptureDescribing) -> String? {
        guard let raw = c.mediaCategory?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else { return nil }
        let acronyms: Set<String> = ["ui", "ux", "ai", "api", "pdf", "qr"]
        return raw
            .split { $0 == "-" || $0 == "_" || $0 == " " }
            .map { word in acronyms.contains(word.lowercased()) ? word.uppercased() : word.prefix(1).uppercased() + word.dropFirst().lowercased() }
            .joined(separator: " ")
    }
}

struct CaptureMenu: View {
    @ObservedObject var app: AppModel
    let hit: SearchHit
    var body: some View {
        if let url = hit.webURL { Button("Open Source") { NSWorkspace.shared.open(url) } }
        Button("Copy for an Agent") { Clipboard.copy(AgentMarkdown.block(for: hit)) }
        Divider()
        Button("Delete", role: .destructive) {
            Task { try? await app.client.deleteCapture(id: hit.id) }
        }
    }
}
