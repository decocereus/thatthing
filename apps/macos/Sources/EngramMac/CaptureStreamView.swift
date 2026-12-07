import AppKit
import SwiftUI

enum StreamSort: String, CaseIterable, Identifiable {
    case newest, oldest, title

    var id: String { rawValue }

    var label: String {
        switch self {
        case .newest: "Newest"
        case .oldest: "Oldest"
        case .title: "Title"
        }
    }
}

/// The middle column: search, filters, and the cards for the current sidebar selection.
struct CaptureStreamView: View {
    @ObservedObject var client: DaemonClient
    @ObservedObject var router: AppRouter

    @State private var hits: [SearchHit] = []
    @State private var hasLoaded = false
    @State private var loadFailed = false
    @State private var searchText = ""
    @State private var debouncedSearch = ""
    @State private var sort: StreamSort = .newest
    @State private var kindFilter: CaptureKind?
    @State private var pinnedOnly = false
    @State private var pendingDelete: SearchHit?
    @State private var toast: HUDToast?
    @FocusState private var searchFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            header
            searchField
            filterBar
            Theme.hairline.frame(height: 1)
            content
        }
        .background(Theme.streamBackground)
        .overlay(alignment: .bottom) {
            if let toast {
                ToastView(
                    message: toast.message,
                    symbol: toast.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill",
                    tint: toast.isError ? Theme.danger : Theme.success
                )
                .padding(.bottom, 16)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .task(id: reloadKey) {
            await reload()
        }
        .task(id: searchText) {
            // Debounce typing; an emptied field applies at once.
            if !searchText.isEmpty {
                try? await Task.sleep(for: .milliseconds(180))
            }
            guard !Task.isCancelled else { return }
            debouncedSearch = searchText
        }
        .onChange(of: router.sidebar) { _, _ in
            kindFilter = nil
            pinnedOnly = false
        }
        .task(id: router.focusSearchTrigger) {
            // Find (⌘F). The handled marker stops an old request from replaying when the stream reappears.
            guard router.focusSearchTrigger != router.handledSearchTrigger else { return }
            router.handledSearchTrigger = router.focusSearchTrigger
            searchFocused = true
        }
        .confirmationDialog(
            "Delete “\(pendingDelete?.displayTitle ?? "")”?",
            isPresented: Binding(get: { pendingDelete != nil }, set: { if !$0 { pendingDelete = nil } }),
            presenting: pendingDelete
        ) { hit in
            Button("Delete Capture", role: .destructive) { delete(hit) }
        } message: { _ in
            Text("This removes the note from your vault. It can't be undone.")
        }
    }

    // MARK: - Header

    private var header: some View {
        TitlebarStrip(horizontalPadding: 14) {
            SidebarRevealControls(router: router)
            HStack(alignment: .firstTextBaseline, spacing: 7) {
                Text(title)
                    .font(.system(size: 14, weight: .semibold))
                    .lineLimit(1)
                if hasLoaded {
                    Text("\(visibleHits.count)")
                        .font(.system(size: 12).monospacedDigit())
                        .foregroundStyle(.tertiary)
                }
            }
            .allowsHitTesting(false)
            Spacer(minLength: 8)
            Button(action: router.openCapture) {
                HStack(spacing: 4) {
                    Image(systemName: "plus").font(.system(size: 10, weight: .semibold))
                    Text("Capture")
                }
            }
            .buttonStyle(SoftButtonStyle())
            .help("Quick Capture (⌥⌘E)")
        }
    }

    private var searchField: some View {
        HStack(spacing: 7) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 12, weight: .regular))
                .foregroundStyle(.tertiary)
            TextField("Search by intent, title, or content", text: $searchText)
                .textFieldStyle(.plain)
                .font(.system(size: 13))
                .focused($searchFocused)
                .onKeyPress(.downArrow) {
                    moveSelection(by: 1)
                    return .handled
                }
                .onKeyPress(.upArrow) {
                    moveSelection(by: -1)
                    return .handled
                }
                .onKeyPress(.escape) {
                    guard !searchText.isEmpty else { return .ignored }
                    searchText = ""
                    return .handled
                }
            if !searchText.isEmpty {
                Button {
                    searchText = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(.tertiary)
                }
                .buttonStyle(.plain)
                .help("Clear search")
            } else if !searchFocused {
                Text("⌘F")
                    .font(.system(size: 11))
                    .foregroundStyle(.quaternary)
            }
        }
        .padding(.horizontal, 9)
        .frame(height: 30)
        .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .strokeBorder(searchFocused ? Theme.accent.opacity(0.7) : Theme.hairline, lineWidth: 1)
        }
        .padding(.horizontal, 14)
        .padding(.top, 2)
    }

    private var filterBar: some View {
        HStack(spacing: 6) {
            PillMenu(title: sortTitle, symbol: "arrow.up.arrow.down") {
                Picker("Sort", selection: $sort) {
                    ForEach(StreamSort.allCases) { option in
                        Text(option.label).tag(option)
                    }
                }
                .pickerStyle(.inline)
                .labelsHidden()
            }
            if !isKindSection, !availableKinds.isEmpty {
                PillMenu(title: kindFilter?.plural ?? "All types", isHighlighted: kindFilter != nil) {
                    Picker("Type", selection: $kindFilter) {
                        Text("All types").tag(CaptureKind?.none)
                        ForEach(availableKinds) { kind in
                            Label(kind.plural, systemImage: kind.symbol).tag(CaptureKind?.some(kind))
                        }
                    }
                    .pickerStyle(.inline)
                    .labelsHidden()
                }
            }
            if router.sidebar != .pinned {
                FilterPill(title: "Pinned", symbol: pinnedOnly ? "pin.fill" : "pin", isOn: pinnedOnly) {
                    pinnedOnly.toggle()
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 14)
        .padding(.top, 8)
        .padding(.bottom, 10)
    }

    // MARK: - Content

    @ViewBuilder
    private var content: some View {
        if !hasLoaded {
            ProgressView()
                .controlSize(.small)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if visibleHits.isEmpty {
            emptyState
        } else {
            ScrollViewReader { proxy in
                ScrollView {
                    let listed = visibleHits
                    let selected = listed.firstIndex { $0.id == router.selectedCaptureID }
                    LazyVStack(spacing: 0) {
                        ForEach(Array(listed.enumerated()), id: \.element.id) { index, hit in
                            CaptureCardView(
                                hit: hit,
                                imageURL: client.imageURL(for: hit),
                                spaceName: client.status?.spaceName(for: hit.space) ?? hit.space,
                                showsSpace: !isSpaceSection,
                                showsSnippet: !debouncedSearch.isEmpty,
                                isSelected: index == selected,
                                // The selection highlight replaces the hairlines on both of its sides.
                                showsSeparator: index < listed.count - 1 && index != selected && index + 1 != selected,
                                actions: actions(for: hit)
                            )
                            .id(hit.id)
                        }
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
                }
                .onChange(of: router.selectedCaptureID) { _, id in
                    if let id {
                        withAnimation(.easeOut(duration: 0.15)) { proxy.scrollTo(id) }
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var emptyState: some View {
        VStack(spacing: 14) {
            Image(systemName: emptySymbol)
                .font(.system(size: 28, weight: .light))
                .foregroundStyle(.tertiary)
            VStack(spacing: 5) {
                Text(emptyTitle)
                    .font(.system(size: 14, weight: .semibold))
                Text(emptyDetail)
                    .font(.system(size: 12.5))
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 290)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if loadFailed {
                Button("Try Again") {
                    Task {
                        await client.ensureDaemonRunning()
                        await reload()
                    }
                }
                .buttonStyle(SoftButtonStyle())
            } else if isFiltering {
                Button("Clear Filters") {
                    searchText = ""
                    kindFilter = nil
                    pinnedOnly = false
                }
                .buttonStyle(SoftButtonStyle())
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    Button(action: router.openCapture) {
                        ShortcutHint(keys: ["⌥", "⌘", "E"], label: "Quick Capture from any app")
                    }
                    .buttonStyle(.plain)
                    Button(action: router.openRecall) {
                        ShortcutHint(keys: ["⌥", "⌘", "K"], label: "Instant Recall from any app")
                    }
                    .buttonStyle(.plain)
                }
                .padding(.top, 4)
                Text("Or drop a link, text, or an image on this window.")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.tertiary)
            }
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Query

    private struct ReloadKey: Equatable {
        let sidebar: SidebarItem
        let search: String
        let kind: CaptureKind?
        let pinnedOnly: Bool
        let revision: Int
    }

    private var reloadKey: ReloadKey {
        ReloadKey(
            sidebar: router.sidebar, search: debouncedSearch, kind: kindFilter,
            pinnedOnly: pinnedOnly, revision: client.revision
        )
    }

    private var query: CaptureQuery {
        var query = CaptureQuery(text: debouncedSearch)
        query.type = kindFilter?.apiValue
        query.pinnedOnly = pinnedOnly
        switch router.sidebar {
        case .pinned: query.pinnedOnly = true
        case .inbox: query.space = "inbox"
        case .archived: query.includeArchived = true
        case .kind(let kind): query.type = kind.apiValue
        case .space(let slug): query.space = slug
        case .all, .agents, .sync: break
        }
        return query
    }

    private func reload() async {
        guard router.sidebar.isLibrary else { return }
        do {
            var fetched = try await client.fetchCaptures(query)
            guard !Task.isCancelled else { return }
            if router.sidebar == .archived {
                fetched = fetched.filter(\.isArchived)
            }
            hits = fetched
            loadFailed = false
        } catch {
            guard !Task.isCancelled else { return }
            hits = []
            loadFailed = true
        }
        hasLoaded = true
        reconcileSelection()
    }

    /// Keeps a valid selection: the current one if it is still listed or was opened from outside, else the first card.
    private func reconcileSelection() {
        let listed = visibleHits
        if let selected = router.selectedCaptureID {
            if listed.contains(where: { $0.id == selected }) { return }
            if selected == router.revealedCaptureID { return }
        }
        router.selectedCaptureID = listed.first?.id
    }

    private var visibleHits: [SearchHit] {
        switch sort {
        case .newest:
            // Search results arrive ranked by relevance; keep that order.
            return debouncedSearch.isEmpty ? hits.sorted { $0.capturedAt > $1.capturedAt } : hits
        case .oldest:
            return hits.sorted { $0.capturedAt < $1.capturedAt }
        case .title:
            return hits.sorted { $0.displayTitle.localizedCaseInsensitiveCompare($1.displayTitle) == .orderedAscending }
        }
    }

    private var sortTitle: String {
        sort == .newest && !debouncedSearch.isEmpty ? "Relevance" : sort.label
    }

    private var availableKinds: [CaptureKind] {
        CaptureKind.allCases.filter { (client.status?.count(of: $0) ?? 0) > 0 }
    }

    private var isKindSection: Bool {
        if case .kind = router.sidebar { return true }
        return false
    }

    private var isSpaceSection: Bool {
        switch router.sidebar {
        case .space, .inbox: true
        default: false
        }
    }

    private var isFiltering: Bool {
        !debouncedSearch.isEmpty || kindFilter != nil || pinnedOnly
    }

    private var title: String {
        switch router.sidebar {
        case .all: "All Captures"
        case .pinned: "Pinned"
        case .inbox: "Inbox"
        case .archived: "Archived"
        case .kind(let kind): kind.plural
        case .space(let slug): client.status?.spaceName(for: slug) ?? Format.titleCase(slug: slug)
        case .agents: "Connect Agents"
        case .sync: "Sync & Vault"
        }
    }

    private var emptySymbol: String {
        if loadFailed { return "bolt.slash" }
        if isFiltering { return "magnifyingglass" }
        switch router.sidebar {
        case .pinned: return "pin"
        case .inbox: return "tray"
        case .archived: return "archivebox"
        default: return "square.stack"
        }
    }

    private var emptyTitle: String {
        if loadFailed { return "Can't reach the daemon" }
        if isFiltering { return "No matches" }
        switch router.sidebar {
        case .pinned: return "Nothing pinned"
        case .inbox: return "Inbox zero"
        case .archived: return "Nothing archived"
        case .kind(let kind): return "No \(kind.plural.lowercased()) yet"
        case .space: return "This space is empty"
        default: return "Your Second Brain starts here"
        }
    }

    private var emptyDetail: String {
        if loadFailed {
            return client.lastError ?? "Engram's local daemon isn't answering."
        }
        if isFiltering {
            return "Nothing here matches the search and filters. Try the words you used in the intent."
        }
        switch router.sidebar {
        case .pinned: return "Pin the captures you return to most. Agents see pinned captures first."
        case .inbox: return "Captures land here when Engram can't tell which space they belong to."
        case .archived: return "Archived captures stay in your vault but leave the stream and agent results."
        default: return "Save a video, article, post, or screenshot with the reason you want it back. Every agent you connect can recall it."
        }
    }

    // MARK: - Actions

    private func actions(for hit: SearchHit) -> CaptureCardActions {
        CaptureCardActions(
            select: {
                router.revealedCaptureID = nil
                router.selectedCaptureID = hit.id
            },
            togglePin: { update(hit, CapturePatch(pinned: !hit.pinned)) },
            copyForAgent: { copyForAgent(hit) },
            openURL: {
                if let url = hit.webURL { NSWorkspace.shared.open(url) }
            },
            toggleArchive: { update(hit, CapturePatch(status: hit.isArchived ? "active" : "archived")) },
            delete: { pendingDelete = hit }
        )
    }

    private func update(_ hit: SearchHit, _ patch: CapturePatch) {
        Task {
            do {
                _ = try await client.updateCapture(id: hit.id, patch: patch)
            } catch {
                show(toast: error.localizedDescription, isError: true)
            }
        }
    }

    private func delete(_ hit: SearchHit) {
        Task {
            do {
                try await client.deleteCapture(id: hit.id)
            } catch {
                show(toast: error.localizedDescription, isError: true)
            }
        }
    }

    /// Copies the full capture, body included. Falls back to the list data if the fetch fails.
    private func copyForAgent(_ hit: SearchHit) {
        Task {
            if let item = try? await client.fetchCaptureDetail(id: hit.id) {
                Clipboard.copy(AgentMarkdown.document(for: item))
            } else {
                Clipboard.copy(AgentMarkdown.block(for: hit))
            }
            show(toast: "Copied for your agent")
        }
    }

    private func show(toast message: String, isError: Bool = false) {
        let next = HUDToast(message: message, isError: isError)
        withAnimation(.spring(response: 0.3, dampingFraction: 0.8)) { toast = next }
        Task {
            try? await Task.sleep(for: .seconds(isError ? 3 : 1.6))
            withAnimation(.easeOut(duration: 0.2)) {
                if toast == next { toast = nil }
            }
        }
    }

    private func moveSelection(by offset: Int) {
        let listed = visibleHits
        guard !listed.isEmpty else { return }
        let current = listed.firstIndex { $0.id == router.selectedCaptureID } ?? -1
        let next = min(max(current + offset, 0), listed.count - 1)
        router.revealedCaptureID = nil
        router.selectedCaptureID = listed[next].id
    }
}
