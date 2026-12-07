import AppKit
import SwiftUI

/// The third column: the full capture, with its metadata editable in place and its body set for reading.
struct CaptureDetailView: View {
    @ObservedObject var client: DaemonClient
    @ObservedObject var router: AppRouter

    private enum Field: Hashable { case title, intent, newTag }
    private enum Busy: Hashable { case enrich, body }

    @State private var item: CaptureItemResponse?
    @State private var blocks: [ReaderBlock] = []
    @State private var isLoading = false
    @State private var loadError: String?
    @State private var actionError: String?

    @State private var titleDraft = ""
    @State private var intentDraft = ""
    @State private var newTag = ""
    @State private var bodyDraft = ""
    @State private var isEditingBody = false
    @State private var busy: Set<Busy> = []
    @State private var didCopy = false
    @State private var confirmDelete = false
    @FocusState private var focus: Field?

    private var captureID: String? { router.selectedCaptureID }

    var body: some View {
        Group {
            if let item {
                loaded(item)
            } else {
                VStack(spacing: 0) {
                    // Keeps the top of an empty reader draggable, like the other columns.
                    TitlebarStrip { Spacer() }
                    Group {
                        if isLoading {
                            ProgressView().controlSize(.small)
                        } else if let loadError {
                            placeholder(
                                symbol: "exclamationmark.triangle", title: "Couldn't open this capture",
                                detail: loadError
                            )
                        } else {
                            placeholder(
                                symbol: "doc.text.magnifyingglass", title: "Select a capture",
                                detail: "Its intent, tags, and full content open here, ready to edit or hand to an agent."
                            )
                        }
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.readerBackground)
        .task(id: captureID) {
            await load()
        }
        .onChange(of: captureID) { oldID, _ in
            // Save edits in progress to the capture they were made on.
            if let oldID, let item, item.frontmatter.id == oldID {
                commitDrafts(to: oldID, original: item.frontmatter)
            }
        }
        .onChange(of: client.revision) { _, _ in
            Task { await refreshIfIdle() }
        }
        .onChange(of: focus) { old, _ in
            if old == .title { commitTitle() }
            if old == .intent { commitIntent() }
            if old == .newTag { commitNewTag() }
        }
    }

    // MARK: - Loaded

    private func loaded(_ item: CaptureItemResponse) -> some View {
        let meta = item.frontmatter
        return VStack(spacing: 0) {
            toolbar(item)
            Theme.hairline.frame(height: 1)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    eyebrow(meta)
                    titleEditor
                        .padding(.top, 10)
                    intentEditor(meta)
                        .padding(.top, 16)
                    properties(meta)
                        .padding(.top, 14)
                    hero(meta)
                    if let summary = meta.summary {
                        VStack(alignment: .leading, spacing: 7) {
                            sectionLabel("Summary")
                            Text(summary)
                                .font(.system(size: 14))
                                .lineSpacing(5)
                                .foregroundStyle(.primary.opacity(0.82))
                                .textSelection(.enabled)
                        }
                        .padding(.top, 26)
                    }
                    bodySection(item)
                        .padding(.top, 26)
                }
                .padding(.horizontal, 36)
                .padding(.top, 26)
                .padding(.bottom, 48)
                .frame(maxWidth: 680 + 72, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
            .id(meta.id)
        }
        .confirmationDialog("Delete “\(meta.displayTitle)”?", isPresented: $confirmDelete) {
            Button("Delete Capture", role: .destructive) { delete(meta.id) }
        } message: {
            Text("This removes the note from your vault. It can't be undone.")
        }
    }

    private func toolbar(_ item: CaptureItemResponse) -> some View {
        let meta = item.frontmatter
        return TitlebarStrip {
            HStack(spacing: 1) {
                IconButton(
                    symbol: meta.pinned ? "pin.fill" : "pin", help: meta.pinned ? "Unpin" : "Pin",
                    isActive: meta.pinned
                ) {
                    patch(CapturePatch(pinned: !meta.pinned))
                }
                if let url = meta.webURL {
                    IconButton(symbol: "safari", help: "Open Original") {
                        NSWorkspace.shared.open(url)
                    }
                }
                IconButton(
                    symbol: "arrow.triangle.2.circlepath",
                    help: "Re-enrich: fetch the title, summary, and content again",
                    isBusy: busy.contains(.enrich)
                ) {
                    enrich(meta.id)
                }
                IconButton(symbol: "folder", help: "Reveal in Finder") {
                    reveal(item)
                }
                IconButton(
                    symbol: meta.isArchived ? "tray.and.arrow.up" : "archivebox",
                    help: meta.isArchived ? "Unarchive" : "Archive"
                ) {
                    patch(CapturePatch(status: meta.isArchived ? "active" : "archived"))
                }
                IconButton(symbol: "trash", help: "Delete") {
                    confirmDelete = true
                }
            }

            Spacer(minLength: 8)

            if let actionError {
                Label(actionError, systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Theme.danger)
                    .lineLimit(1)
                    .help(actionError)
            }

            Button {
                copyForAgent(item)
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: didCopy ? "checkmark" : "doc.on.doc")
                        .font(.system(size: 10, weight: .semibold))
                        .contentTransition(.symbolEffect(.replace))
                    Text(didCopy ? "Copied" : "Copy for Agent")
                }
            }
            .buttonStyle(PrimaryButtonStyle())
            .help("Copy the intent, metadata, and full content as Markdown, ready to paste into any chat")
        }
    }

    // MARK: - Header

    /// The local screenshot if there is one, else the page's image. Draws nothing when neither loads.
    @ViewBuilder
    private func hero(_ meta: CaptureFrontmatter) -> some View {
        if let attachment = client.attachmentURL(for: meta.attachmentPath) {
            // A local screenshot: show the whole image, uncropped.
            HeroImage(candidates: [attachment], crop: false, duration: nil, showsPlay: false)
                .onTapGesture(count: 2) { openAttachment(meta) }
                .help("Double-click to open the image")
        } else if !remoteHeroCandidates(meta).isEmpty {
            HeroImage(
                candidates: remoteHeroCandidates(meta), crop: true,
                duration: meta.durationSecs, showsPlay: meta.kind == .video
            )
            .onTapGesture {
                if let url = meta.webURL { NSWorkspace.shared.open(url) }
            }
            .help(meta.kind == .video ? "Open the video" : "Open the original")
        }
    }

    /// The saved thumbnail first. A YouTube capture also tries YouTube's own files, largest first.
    private func remoteHeroCandidates(_ meta: CaptureFrontmatter) -> [URL] {
        var urls = [meta.thumbnailURL.flatMap { URL(string: $0) }]
        for quality in ["maxresdefault", "hqdefault"] {
            urls.append(DaemonClient.youTubeThumbnail(for: meta.sourceURL, quality: quality))
        }
        var seen = Set<URL>()
        return urls.compactMap { $0 }.filter { seen.insert($0).inserted }
    }

    private func eyebrow(_ meta: CaptureFrontmatter) -> some View {
        HStack(spacing: 6) {
            Image(systemName: meta.kind.symbol)
                .font(.system(size: 11, weight: .regular))
                .foregroundStyle(.secondary)
            Text(metaParts(meta).joined(separator: "  ·  "))
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .help("Captured \(Format.fullDate(meta.capturedAt))")
            Spacer(minLength: 8)
            if let confidence = meta.confidence {
                ConfidenceIndicator(value: confidence)
            }
        }
    }

    private func metaParts(_ meta: CaptureFrontmatter) -> [String] {
        var parts = [meta.kind.singular]
        parts += [meta.displayDomain, meta.author].compactMap { $0 }
        if let duration = meta.durationSecs {
            parts.append(Format.duration(duration))
        }
        if let words = meta.wordCount, words > 0 {
            parts.append(meta.kind == .video ? Format.wordCount(words) : Format.readingTime(words: words))
        }
        parts.append(Format.shortDate(meta.capturedAt))
        return parts
    }

    private var titleEditor: some View {
        TextField("Title", text: $titleDraft, axis: .vertical)
            .textFieldStyle(.plain)
            .font(.system(size: 22, weight: .bold))
            .lineSpacing(2)
            .lineLimit(1...4)
            .focused($focus, equals: .title)
            .onSubmit { focus = nil }
    }

    /// The user's own words, set in serif italic on a neutral wash with one accent rule.
    private func intentEditor(_ meta: CaptureFrontmatter) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            TextField("Why did you save this? When should your agents surface it?", text: $intentDraft, axis: .vertical)
                .textFieldStyle(.plain)
                .font(Theme.intentFont(size: 15))
                .lineSpacing(3.5)
                .lineLimit(1...8)
                .focused($focus, equals: .intent)
            if intentDraft != meta.intent {
                Button("Save") { focus = nil; commitIntent() }
                    .buttonStyle(SoftButtonStyle())
                    .transition(.opacity)
            }
        }
        .padding(.leading, 16)
        .padding(.trailing, 12)
        .padding(.vertical, 11)
        .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(alignment: .leading) {
            Capsule()
                .fill(Theme.accent)
                .frame(width: 2.5)
                .padding(.vertical, 9)
                .padding(.leading, 5)
        }
        .overlay {
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(Color.primary.opacity(focus == .intent ? 0.16 : 0), lineWidth: 1)
        }
        .animation(.easeOut(duration: 0.12), value: intentDraft != meta.intent)
        .accessibilityLabel("Intent")
    }

    /// One wrapping line: the space, the tags, and the field that adds a tag. The source link sits under it.
    private func properties(_ meta: CaptureFrontmatter) -> some View {
        VStack(alignment: .leading, spacing: 9) {
            FlowLayout(spacing: 5, lineSpacing: 5) {
                PillMenu(
                    title: client.status?.spaceName(for: meta.space) ?? meta.space,
                    symbol: Theme.spaceSymbol(meta.space)
                ) {
                    ForEach(client.status?.spaceCounts ?? []) { space in
                        Button {
                            if space.slug != meta.space { patch(CapturePatch(space: space.slug)) }
                        } label: {
                            Label(space.name, systemImage: space.slug == meta.space ? "checkmark" : Theme.spaceSymbol(space.slug))
                        }
                    }
                }
                .help("Move to another space")
                ForEach(meta.tags, id: \.self) { tag in
                    TagChip(tag: tag) {
                        patch(CapturePatch(tags: meta.tags.filter { $0 != tag }))
                    }
                }
                HStack(spacing: 4) {
                    Image(systemName: "plus")
                        .font(.system(size: 8.5, weight: .semibold))
                        .foregroundStyle(.tertiary)
                    TextField("Add tag", text: $newTag)
                        .textFieldStyle(.plain)
                        .font(.system(size: 11.5))
                        .frame(width: 64)
                        .focused($focus, equals: .newTag)
                        .onSubmit { commitNewTag() }
                }
                .padding(.horizontal, 7)
                .frame(height: 22)
                .overlay {
                    RoundedRectangle(cornerRadius: 5, style: .continuous)
                        .strokeBorder(
                            focus == .newTag ? Theme.accent.opacity(0.7) : Theme.hairline,
                            style: StrokeStyle(lineWidth: 1, dash: focus == .newTag ? [] : [3, 2.5])
                        )
                }
            }
            if let url = meta.sourceURL {
                SourceLink(text: url) {
                    if let link = meta.webURL { NSWorkspace.shared.open(link) }
                }
            }
        }
    }

    private func sectionLabel(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 11.5, weight: .semibold))
            .foregroundStyle(.secondary)
    }

    // MARK: - Body

    private func bodySection(_ item: CaptureItemResponse) -> some View {
        let meta = item.frontmatter
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                sectionLabel(isEditingBody ? "Raw note" : meta.kind.bodyLabel)
                Spacer()
                if isEditingBody {
                    Button("Cancel") {
                        isEditingBody = false
                        bodyDraft = item.body
                    }
                    .buttonStyle(SoftButtonStyle())
                    .keyboardShortcut(.cancelAction)
                    Button {
                        saveBody(item)
                    } label: {
                        HStack(spacing: 5) {
                            if busy.contains(.body) {
                                ProgressView().controlSize(.small).scaleEffect(0.7).frame(width: 12, height: 12)
                            }
                            Text("Save Note")
                        }
                    }
                    .buttonStyle(PrimaryButtonStyle())
                    .keyboardShortcut("s", modifiers: .command)
                    .disabled(busy.contains(.body))
                } else {
                    IconButton(symbol: "square.and.pencil", help: "Edit Raw Note", size: 24) {
                        bodyDraft = item.body
                        isEditingBody = true
                    }
                }
            }
            .frame(height: 26)
            Theme.hairline
                .frame(height: 1)
                .padding(.top, 6)
                .padding(.bottom, 18)

            if isEditingBody {
                TextEditor(text: $bodyDraft)
                    .font(.system(size: 13, design: .monospaced))
                    .lineSpacing(3)
                    .scrollContentBackground(.hidden)
                    .padding(8)
                    .frame(minHeight: 340)
                    .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay {
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .strokeBorder(Theme.accent.opacity(0.55), lineWidth: 1)
                    }
            } else if blocks.isEmpty {
                Text("No content was captured. Re-enrich to fetch it, or write a note with Edit Raw Note.")
                    .font(.system(size: 13))
                    .foregroundStyle(.tertiary)
            } else {
                ReaderView(blocks: blocks, onSeek: seekHandler(for: meta))
            }
        }
    }

    /// YouTube sources open at the clicked transcript timestamp.
    private func seekHandler(for meta: CaptureFrontmatter) -> ((Int) -> Void)? {
        guard meta.kind == .video, let source = meta.sourceURL,
              let base = URLComponents(string: source),
              let host = base.host, host.contains("youtube.com") || host.contains("youtu.be")
        else { return nil }
        return { seconds in
            var components = base
            var items = (components.queryItems ?? []).filter { $0.name != "t" }
            items.append(URLQueryItem(name: "t", value: "\(seconds)s"))
            components.queryItems = items
            if let url = components.url { NSWorkspace.shared.open(url) }
        }
    }

    private func placeholder(symbol: String, title: String, detail: String) -> some View {
        VStack(spacing: 10) {
            Image(systemName: symbol)
                .font(.system(size: 28, weight: .light))
                .foregroundStyle(.tertiary)
            Text(title).font(.system(size: 14, weight: .semibold))
            Text(detail)
                .font(.system(size: 12.5))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 300)
        }
        .padding(30)
    }

    // MARK: - Loading

    private func load() async {
        guard let id = captureID else {
            item = nil
            loadError = nil
            return
        }
        // The previous capture stays on screen until the new one arrives, so switching doesn't flash.
        if item?.frontmatter.id != id {
            isEditingBody = false
            actionError = nil
        }
        isLoading = true
        do {
            let fetched = try await client.fetchCaptureDetail(id: id)
            guard !Task.isCancelled else { return }
            apply(fetched, keepingFocusedDrafts: false)
            loadError = nil
        } catch {
            guard !Task.isCancelled else { return }
            item = nil
            loadError = error.localizedDescription
        }
        isLoading = false
    }

    /// Picks up changes made elsewhere (the stream, an agent). A field being edited keeps its draft.
    private func refreshIfIdle() async {
        guard let id = captureID, item?.frontmatter.id == id, busy.isEmpty else { return }
        guard let fetched = try? await client.fetchCaptureDetail(id: id) else {
            // The capture was deleted elsewhere.
            if captureID == id, client.isConnected { item = nil }
            return
        }
        guard captureID == id else { return }
        apply(fetched, keepingFocusedDrafts: true)
    }

    private func apply(_ fetched: CaptureItemResponse, keepingFocusedDrafts: Bool) {
        let bodyChanged = item?.body != fetched.body
        item = fetched
        if !(keepingFocusedDrafts && focus == .title) {
            titleDraft = fetched.frontmatter.title
        }
        if !(keepingFocusedDrafts && focus == .intent) {
            intentDraft = fetched.frontmatter.intent
        }
        if bodyChanged {
            blocks = ReaderParser.parse(fetched.body)
        }
    }

    // MARK: - Edits

    private func patch(_ patch: CapturePatch) {
        guard let id = item?.frontmatter.id else { return }
        send(patch, to: id)
    }

    private func send(_ patch: CapturePatch, to id: String) {
        actionError = nil
        Task {
            do {
                let updated = try await client.updateCapture(id: id, patch: patch)
                if captureID == id {
                    apply(updated, keepingFocusedDrafts: true)
                }
            } catch {
                actionError = error.localizedDescription
            }
        }
    }

    private func commitTitle() {
        guard let meta = item?.frontmatter else { return }
        let title = titleDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else {
            titleDraft = meta.title
            return
        }
        if title != meta.title { patch(CapturePatch(title: title)) }
    }

    private func commitIntent() {
        guard let meta = item?.frontmatter else { return }
        let intent = intentDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        if intent != meta.intent { patch(CapturePatch(intent: intent)) }
    }

    private func commitNewTag() {
        guard let meta = item?.frontmatter else { return }
        let added = newTag.split(whereSeparator: { $0 == "," || $0.isWhitespace })
            .map { $0.trimmingCharacters(in: CharacterSet(charactersIn: "#")).lowercased() }
            .filter { !$0.isEmpty && !meta.tags.contains($0) }
        newTag = ""
        guard !added.isEmpty else { return }
        var seen = Set(meta.tags)
        patch(CapturePatch(tags: meta.tags + added.filter { seen.insert($0).inserted }))
    }

    /// Saves title and intent drafts to `id` when the selection moves away mid-edit.
    private func commitDrafts(to id: String, original: CaptureFrontmatter) {
        var patch = CapturePatch()
        let title = titleDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        if !title.isEmpty, title != original.title { patch.title = title }
        let intent = intentDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        if intent != original.intent { patch.intent = intent }
        guard patch.title != nil || patch.intent != nil else { return }
        send(patch, to: id)
    }

    private func saveBody(_ item: CaptureItemResponse) {
        let id = item.frontmatter.id
        busy.insert(.body)
        actionError = nil
        Task {
            do {
                let updated = try await client.updateCapture(id: id, patch: CapturePatch(body: bodyDraft))
                if captureID == id {
                    isEditingBody = false
                    apply(updated, keepingFocusedDrafts: true)
                }
            } catch {
                actionError = error.localizedDescription
            }
            busy.remove(.body)
        }
    }

    private func enrich(_ id: String) {
        busy.insert(.enrich)
        actionError = nil
        Task {
            do {
                let updated = try await client.enrichCapture(id: id)
                if captureID == id {
                    apply(updated, keepingFocusedDrafts: true)
                }
            } catch {
                actionError = error.localizedDescription
            }
            busy.remove(.enrich)
        }
    }

    private func delete(_ id: String) {
        Task {
            do {
                try await client.deleteCapture(id: id)
                if router.selectedCaptureID == id {
                    router.revealedCaptureID = nil
                    router.selectedCaptureID = nil
                }
            } catch {
                actionError = error.localizedDescription
            }
        }
    }

    private func copyForAgent(_ item: CaptureItemResponse) {
        Clipboard.copy(AgentMarkdown.document(for: item))
        withAnimation(.easeOut(duration: 0.15)) { didCopy = true }
        Task {
            try? await Task.sleep(for: .seconds(1.6))
            withAnimation(.easeOut(duration: 0.15)) { didCopy = false }
        }
    }

    private func vaultFile(_ relativePath: String?) -> URL? {
        guard let relativePath, !relativePath.isEmpty,
              let vault = client.status?.vaultDir, !vault.isEmpty
        else { return nil }
        return URL(fileURLWithPath: vault).appendingPathComponent(relativePath)
    }

    private func reveal(_ item: CaptureItemResponse) {
        guard let file = vaultFile(item.relPath) else {
            actionError = "The vault location isn't known yet."
            return
        }
        NSWorkspace.shared.activateFileViewerSelecting([file])
    }

    private func openAttachment(_ meta: CaptureFrontmatter) {
        if let file = vaultFile(meta.attachmentPath) {
            NSWorkspace.shared.open(file)
        }
    }
}

/// A small ring showing how confident Engram was when it filed the capture.
/// It stays neutral unless the confidence is low enough to deserve a second look.
private struct ConfidenceIndicator: View {
    let value: Double

    private var clamped: Double { min(max(value, 0), 1) }

    private var color: Color {
        clamped >= 0.5 ? Color.primary.opacity(0.5) : Theme.amber
    }

    var body: some View {
        HStack(spacing: 5) {
            ZStack {
                Circle().stroke(Color.primary.opacity(0.12), lineWidth: 2)
                Circle()
                    .trim(from: 0, to: clamped)
                    .stroke(color, style: StrokeStyle(lineWidth: 2, lineCap: .round))
                    .rotationEffect(.degrees(-90))
            }
            .frame(width: 11, height: 11)
            Text("\(Int((clamped * 100).rounded()))%")
                .font(.system(size: 11).monospacedDigit())
                .foregroundStyle(.tertiary)
        }
        .help("Engram's confidence in how it classified and filed this capture")
    }
}

/// The capture's source URL: quiet until hovered, then it reads as the link it is.
private struct SourceLink: View {
    let text: String
    let open: () -> Void

    @State private var isHovered = false

    var body: some View {
        Button(action: open) {
            HStack(spacing: 5) {
                Image(systemName: "link")
                    .font(.system(size: 10, weight: .regular))
                Text(text)
                    .font(.system(size: 12))
                    .underline(isHovered)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            .foregroundStyle(isHovered ? .primary : .secondary)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
        .help("Open the original")
        .contextMenu {
            Button("Copy Link") { Clipboard.copy(text) }
        }
    }
}

/// The picture above the body. It tries each candidate in turn and takes no space until one loads.
private struct HeroImage: View {
    let candidates: [URL]
    /// Remote thumbnails are cropped to 16:9; a local screenshot is shown whole.
    let crop: Bool
    let duration: Int?
    let showsPlay: Bool

    @State private var image: NSImage?

    var body: some View {
        // A stack, not a Group: it exists while empty, so the loading task below has a view to run on.
        VStack(spacing: 0) {
            if let image {
                if crop {
                    Color.clear
                        .aspectRatio(16 / 9, contentMode: .fit)
                        .overlay {
                            Image(nsImage: image)
                                .resizable()
                                .interpolation(.high)
                                .aspectRatio(contentMode: .fill)
                        }
                        .frame(maxWidth: 520)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay {
                            if showsPlay {
                                Image(systemName: "play.fill")
                                    .font(.system(size: 15, weight: .semibold))
                                    .foregroundStyle(.white)
                                    .frame(width: 44, height: 44)
                                    .background(.black.opacity(0.55), in: Circle())
                            }
                        }
                        .overlay(alignment: .bottomTrailing) {
                            if let duration {
                                DurationBadge(seconds: duration).padding(8)
                            }
                        }
                        .overlay { border }
                } else {
                    Image(nsImage: image)
                        .resizable()
                        .interpolation(.high)
                        .aspectRatio(contentMode: .fit)
                        .frame(maxHeight: 380)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay { border }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.top, image == nil ? 0 : 22)
        .task(id: candidates) {
            image = nil
            for url in candidates {
                let loaded = await ImageCache.shared.load(url)
                guard !Task.isCancelled else { return }
                // YouTube answers a missing size with a tiny gray placeholder, so skip anything that small.
                if let loaded, loaded.size.width > 200 || !crop {
                    image = loaded
                    return
                }
            }
        }
    }

    private var border: some View {
        RoundedRectangle(cornerRadius: 8, style: .continuous)
            .strokeBorder(Color.primary.opacity(0.1), lineWidth: 0.5)
    }
}
