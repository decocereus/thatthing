import AppKit
import SwiftUI

struct LibraryView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @State private var items: [SearchHit] = []
    @State private var loaded = false

    var body: some View {
        LibraryPanes(app: app, items: items, loaded: loaded) {
            ItemCard(app: app, client: client, captureID: app.selectedCaptureID)
        }
        .task(id: LoadKey(kind: app.libraryKind, revision: client.revision)) { await load() }
    }

    private struct LoadKey: Equatable {
        let kind: LibraryKind
        let revision: Int
    }

    private func load() async {
        let kind = app.libraryKind
        let typeFilter = kind.types.isEmpty ? nil : kind.types.joined(separator: ",")
        let hits = (try? await client.fetchCaptures(CaptureQuery(type: typeFilter, limit: 300))) ?? []
        guard !Task.isCancelled, kind == app.libraryKind else { return }
        items = hits
        loaded = true
        if app.selectedCaptureID == nil || (!hits.contains { $0.id == app.selectedCaptureID } && kind != .all) {
            app.selectedCaptureID = hits.first?.id
        }
    }
}

struct LibraryPanes<Detail: View>: View {
    @ObservedObject var app: AppModel
    let items: [SearchHit]
    let loaded: Bool
    /// Snapshot hook: opens the "Add why" field on this row.
    var editingWhyID: String? = nil
    @ViewBuilder var detail: () -> Detail
    @FocusState private var listFocused: Bool

    var body: some View {
        GeometryReader { geo in
            HStack(spacing: 0) {
                list.frame(width: min(410, max(216, geo.size.width * 0.40)))
                detail()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .hairline(.leading)
            }
        }
    }

    private var list: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(items) { hit in
                        LibraryRow(app: app, hit: hit, selected: hit.id == app.selectedCaptureID, editingWhy: hit.id == editingWhyID)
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
            .onKeyPress(.downArrow) {
                move(1)
                return .handled
            }
            .onKeyPress(.upArrow) {
                move(-1)
                return .handled
            }
            .onChange(of: app.selectedCaptureID) { _, id in
                if let id { withAnimation(Motion.reduceMotion ? nil : Motion.shift) { proxy.scrollTo(id) } }
            }
        }
    }

    private var emptyText: String {
        switch app.libraryKind {
        case .all: "Press ⌘N to save your first note."
        default: "No \(app.libraryKind.title.lowercased()) yet."
        }
    }

    private func move(_ by: Int) {
        guard !items.isEmpty else { return }
        let i = items.firstIndex { $0.id == app.selectedCaptureID } ?? -1
        let next = items[max(0, min(items.count - 1, i + by))]
        app.selectedCaptureID = next.id
    }
}

struct LibraryFilters: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Filter by type").textStyle(.label, Palette.text3).padding(.leading, 11)
            ScrollView {
                VStack(spacing: 2) {
                    ForEach(LibraryKind.allCases) { kind in
                        let selected = kind == app.libraryKind
                        Button {
                            app.filterLibrary(by: kind)
                        } label: {
                            HStack(spacing: 10) {
                                KindIcon(kind: kind, size: 13).frame(width: 18)
                                Text(kind == .all ? "All saves" : kind.title).textStyle(.body, selected ? Palette.text : Palette.text2)
                                if selected {
                                    Image(systemName: "checkmark").font(.system(size: 10, weight: .semibold))
                                        .foregroundStyle(Palette.text2)
                                }
                                Spacer()
                                if let status = client.status {
                                    Text(count(kind, in: status).formatted()).textStyle(.secondary, Palette.text3).monospacedDigit()
                                }
                            }
                            .padding(.horizontal, 10)
                            .frame(height: 32)
                        }
                        .buttonStyle(PlainPressStyle())
                        .hoverRow(radius: 7)
                        .accessibilityAddTraits(selected ? .isSelected : [])
                    }
                }
            }
        }
    }

    private func count(_ kind: LibraryKind, in status: DaemonStatus) -> Int {
        if kind == .all { return status.captureCount }
        return kind.types.reduce(0) { $0 + (status.typeCounts[$1] ?? 0) }
    }
}

private struct LibraryRow: View {
    @ObservedObject var app: AppModel
    let hit: SearchHit
    let selected: Bool
    var editingWhy = false
    @State private var hovering = false

    var body: some View {
        let needsWhy = CaptureFollowUp.needsWhy(hit)
        VStack(alignment: .leading, spacing: 0) {
            Button {
                app.selectedCaptureID = hit.id
            } label: {
                HStack(spacing: 10) {
                    KindIcon(kind: LibraryKind(type: hit.type), size: 15).frame(width: 18)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(hit.displayTitle).textStyle(.bodyMedium).lineLimit(1)
                        Text(subtitle).textStyle(.label, Palette.text3).fontWeight(.regular).lineLimit(1)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .padding(.horizontal, 12)
                .padding(.top, 12)
                .padding(.bottom, needsWhy ? 4 : 12)
                .contentShape(Rectangle())
            }
            .buttonStyle(PlainPressStyle())
            if needsWhy {
                // Outside the row button so clicks and typing reach the field.
                AddWhyField(client: app.client, captureID: hit.id, editing: editingWhy)
                    .padding(.leading, 40)
                    .padding(.trailing, 12)
                    .padding(.bottom, 10)
            }
        }
        .background {
            RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                .fill(selected ? Palette.raised : (hovering ? Palette.hover : .clear))
        }
        .onHover { hovering = $0 }
        .contextMenu { CaptureMenu(app: app, hit: hit) }
    }

    private var subtitle: String {
        [app.spaceName(hit.space), ItemText.subtitle(hit), When.short(hit.capturedAt), hit.superseded ? "Replaced" : ""].filter {
            !$0.isEmpty
        }.joined(separator: " · ")
    }
}

enum ItemText {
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

    static func kindLine(_ c: any CaptureDescribing) -> String {
        var parts = [LibraryKind(type: c.type).singular]
        if LibraryKind(type: c.type) == .images, let label = imageLabel(c) { parts.append(label) }
        if let w = c.wordCount, w > 0, LibraryKind(type: c.type) == .articles { parts.append(Format.readingTime(words: w)) }
        if let d = c.durationSecs { parts.append(Format.duration(d)) }
        return parts.joined(separator: " · ")
    }

    static func imageLabel(_ c: any CaptureDescribing) -> String? {
        guard let raw = c.mediaCategory?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else { return nil }
        let acronyms: Set<String> = ["ui", "ux", "ai", "api", "pdf", "qr"]
        return
            raw
            .split { $0 == "-" || $0 == "_" || $0 == " " }
            .map { word in
                acronyms.contains(word.lowercased()) ? word.uppercased() : word.prefix(1).uppercased() + word.dropFirst().lowercased()
            }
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
