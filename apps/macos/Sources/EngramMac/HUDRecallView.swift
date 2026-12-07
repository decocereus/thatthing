import SwiftUI

/// Recall mode: search from anywhere, arrow through results, and act on one without opening the app.
struct HUDRecallView: View {
    @ObservedObject var model: HUDModel
    @FocusState private var searchFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            searchField
            Divider().opacity(0.6)
            HStack(spacing: 0) {
                resultsList
                    .frame(width: 318)
                Divider().opacity(0.6)
                previewPane
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            Divider().opacity(0.6)
            footer
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .onAppear {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) {
                searchFocused = true
            }
        }
        .onChange(of: model.query) { _, _ in model.queryChanged() }
    }

    private var searchField: some View {
        HStack(spacing: 10) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(.secondary)
            TextField("Search your Second Brain by intent, topic, or URL...", text: $model.query)
                .textFieldStyle(.plain)
                .font(.system(size: 19, weight: .regular))
                .focused($searchFocused)
            if model.isSearching, model.hasLoadedResults {
                ProgressView().controlSize(.small).scaleEffect(0.7)
            }
        }
        .padding(.horizontal, 16)
        .padding(.bottom, 10)
        .padding(.top, 2)
    }

    // MARK: - Results

    @ViewBuilder
    private var resultsList: some View {
        if model.results.isEmpty {
            emptyResults
        } else {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 1) {
                        Text(model.query.isEmpty ? "RECENT" : "RESULTS")
                            .font(.system(size: 10, weight: .semibold))
                            .tracking(0.6)
                            .foregroundStyle(.tertiary)
                            .padding(.horizontal, 10)
                            .padding(.top, 8)
                            .padding(.bottom, 3)
                        ForEach(model.results) { hit in
                            RecallRow(
                                hit: hit,
                                spaceName: model.spaceName(hit.space),
                                isSelected: hit.id == model.selectedID
                            )
                            .id(hit.id)
                            .onTapGesture { model.selectedID = hit.id }
                            .simultaneousGesture(TapGesture(count: 2).onEnded {
                                model.selectedID = hit.id
                                model.openSelected()
                            })
                        }
                    }
                    .padding(.horizontal, 6)
                    .padding(.bottom, 6)
                }
                .onChange(of: model.selectedID) { _, id in
                    if let id { proxy.scrollTo(id) }
                }
            }
        }
    }

    private var emptyResults: some View {
        VStack(spacing: 8) {
            if !model.hasLoadedResults {
                ProgressView().controlSize(.small)
            } else if !model.client.isConnected {
                emptyMessage(
                    symbol: "bolt.slash", title: "Daemon offline",
                    detail: "Engram can't reach its local daemon."
                )
            } else if model.query.isEmpty {
                emptyMessage(
                    symbol: "sparkles", title: "Nothing saved yet",
                    detail: "Press Tab to capture your first thing."
                )
            } else {
                emptyMessage(
                    symbol: "magnifyingglass", title: "No matches",
                    detail: "Try the words you used in the intent."
                )
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(20)
    }

    private func emptyMessage(symbol: String, title: String, detail: String) -> some View {
        VStack(spacing: 6) {
            Image(systemName: symbol)
                .font(.system(size: 22, weight: .light))
                .foregroundStyle(.tertiary)
                .padding(.bottom, 2)
            Text(title).font(.system(size: 13, weight: .semibold))
            Text(detail)
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
    }

    // MARK: - Preview

    @ViewBuilder
    private var previewPane: some View {
        if let hit = model.selectedHit {
            VStack(alignment: .leading, spacing: 0) {
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        if let image = model.client.imageURL(for: hit) {
                            Thumbnail(url: image, kind: hit.kind, duration: hit.durationSecs, cornerRadius: 10)
                                .frame(maxWidth: .infinity)
                                .frame(height: 128)
                        }
                        HStack(spacing: 6) {
                            TypeBadge(kind: hit.kind)
                            SpacePill(slug: hit.space, name: model.spaceName(hit.space))
                            if hit.pinned {
                                Image(systemName: "pin.fill")
                                    .font(.system(size: 9.5))
                                    .foregroundStyle(Theme.amber)
                            }
                            Spacer(minLength: 0)
                            Text(Format.relative(hit.capturedAt))
                                .font(.system(size: 11))
                                .foregroundStyle(.tertiary)
                        }
                        Text(hit.displayTitle)
                            .font(.system(size: 15, weight: .semibold))
                            .lineLimit(3)
                            .fixedSize(horizontal: false, vertical: true)
                        if let byline = byline(for: hit) {
                            Text(byline)
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                        if hit.hasIntent {
                            IntentQuote(text: hit.intent, size: 13.5, lineLimit: 6)
                                .padding(.vertical, 2)
                        }
                        if !hit.tags.isEmpty {
                            FlowLayout(spacing: 5, lineSpacing: 5) {
                                ForEach(hit.tags, id: \.self) { TagChip(tag: $0) }
                            }
                        }
                        if let excerpt = excerpt(for: hit) {
                            Text(excerpt)
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                                .lineSpacing(2.5)
                                .lineLimit(8)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    .padding(14)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .id(hit.id)

                Divider().opacity(0.6)
                HStack(spacing: 6) {
                    actionButton(
                        hit.webURL == nil ? "Copy Note" : "Open URL", key: "↵",
                        action: model.openSelected
                    )
                    actionButton("Copy for Agent", key: "⌘C", action: model.copySelected)
                    actionButton("Open in App", key: "⌘O", action: model.openSelectedInApp)
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
            }
        } else {
            VStack(spacing: 10) {
                Image(systemName: "brain.head.profile")
                    .font(.system(size: 30, weight: .ultraLight))
                    .foregroundStyle(.tertiary)
                Text("Everything you saved, with the reason you saved it.")
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 220)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func byline(for hit: SearchHit) -> String? {
        let parts = [hit.author, hit.displayDomain].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: "  ·  ")
    }

    private func excerpt(for hit: SearchHit) -> String? {
        let text = hit.snippet.isEmpty ? (hit.summary ?? "") : hit.snippet
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    private func actionButton(_ title: String, key: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Text(title)
                Text(key)
                    .font(.system(size: 10.5, weight: .semibold, design: .rounded))
                    .opacity(0.55)
            }
        }
        .buttonStyle(SoftButtonStyle())
    }

    private var footer: some View {
        HStack(spacing: 14) {
            ShortcutHint(keys: ["↑", "↓"], label: "Navigate")
            ShortcutHint(keys: ["↵"], label: "Open")
            ShortcutHint(keys: ["⌘", "C"], label: "Copy for Agent")
            Spacer()
            ShortcutHint(keys: ["⇥"], label: "Capture")
            ShortcutHint(keys: ["esc"], label: "Close")
        }
        .padding(.horizontal, 14)
        .frame(height: 34)
    }
}

private struct RecallRow: View {
    let hit: SearchHit
    let spaceName: String
    let isSelected: Bool

    @State private var isHovered = false

    var body: some View {
        HStack(alignment: .top, spacing: 9) {
            Image(systemName: hit.kind.symbol)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(hit.kind.color)
                .frame(width: 26, height: 26)
                .background(hit.kind.color.opacity(0.15), in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            VStack(alignment: .leading, spacing: 2.5) {
                Text(hit.displayTitle)
                    .font(.system(size: 12.5, weight: .medium))
                    .lineLimit(1)
                if hit.hasIntent {
                    Text("“\(hit.intent)”")
                        .font(Theme.intentFont(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                HStack(spacing: 5) {
                    Text(spaceName)
                        .font(.system(size: 10, weight: .medium))
                        .foregroundStyle(Theme.spaceColor(hit.space))
                    Text("·").foregroundStyle(.quaternary)
                    Text(Format.relative(hit.capturedAt))
                        .font(.system(size: 10))
                        .foregroundStyle(.tertiary)
                    if hit.pinned {
                        Image(systemName: "pin.fill")
                            .font(.system(size: 8))
                            .foregroundStyle(Theme.amber)
                    }
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 7)
        .background(
            isSelected ? Theme.accent.opacity(0.2) : (isHovered ? Color.primary.opacity(0.05) : .clear),
            in: RoundedRectangle(cornerRadius: 9, style: .continuous)
        )
        .contentShape(Rectangle())
        .onHover { isHovered = $0 }
    }
}
