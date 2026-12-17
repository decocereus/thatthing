import AppKit
import SwiftUI

struct ItemCard: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    let captureID: String?

    @State var item: CaptureItemResponse?
    @State private var related: [RelatedHit] = []
    @State private var reads: ActivityRow?
    @State private var editingWhy = false
    @State private var whyDraft = ""
    @State private var editingTitle = false
    @State private var titleDraft = ""
    @State private var addingLink = false
    @FocusState private var whyFocused: Bool

    var body: some View {
        Group {
            if let item, item.frontmatter.id == captureID || captureID.map({ item.frontmatter.id.hasPrefix($0) }) == true {
                ScrollView { card(item.frontmatter).frame(maxWidth: 640).padding(.horizontal, 24).padding(.vertical, 16) }
                    .scrollIndicators(.never)
            } else if captureID == nil {
                Text("Pick something on the left.")
                    .textStyle(.body, Palette.text3)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                Color.clear
            }
        }
        .task(id: TaskKey(id: captureID, revision: client.revision)) { await load() }
        .task(id: captureID) { await recordOpen() }
    }

    private struct TaskKey: Equatable {
        let id: String?
        let revision: Int
    }

    private func load() async {
        guard let captureID else {
            item = nil
            related = []
            reads = nil
            return
        }
        if let current = reads, current.captureID != captureID && !current.captureID.hasPrefix(captureID) {
            reads = nil
        }
        async let detail = try? client.fetchCaptureDetail(id: captureID)
        async let rel = try? client.fetchRelated(id: captureID, limit: 6)
        async let act = try? client.fetchActivity(captureID: captureID, limit: 1)
        let (d, r, a) = await (detail, rel, act)
        guard !Task.isCancelled, captureID == self.captureID else { return }
        let switchedCapture = d?.frontmatter.id != item?.frontmatter.id
        if d != item {
            item = d
            if switchedCapture {
                editingWhy = false
                editingTitle = false
            }
        }
        related = r ?? []
        reads = a?.first
    }

    private func recordOpen() async {
        guard let captureID else { return }
        try? await Task.sleep(for: .milliseconds(400))
        guard !Task.isCancelled else { return }
        _ = try? await client.recordAccess(id: captureID)
    }

    @ViewBuilder
    private func card(_ c: CaptureFrontmatter) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            if let hit = app.matchedSource, hit.id == c.id, c.type == "screenshot",
                let url = client.attachmentURL(for: c.attachmentPath)
            {
                MatchedScreenshot(url: url, excerpt: hit.snippet)
                    .padding(.bottom, 12)
            } else if let url = client.imageURL(for: c), LibraryKind(type: c.type) != .notes {
                Thumbnail(url: url, source: c.webURL, isVideo: LibraryKind(type: c.type) == .videos, help: SourceLink(c).help)
                    .padding(.bottom, 12)
            }

            Text(ItemText.kindLine(c)).textStyle(.secondary, Palette.text3)

            title(c)
                .padding(.top, 6)
                .padding(.bottom, 9)

            HStack(spacing: 10) {
                AreaPicker(app: app, capture: c)
                Text(When.long(c.capturedAt)).textStyle(.secondary, Palette.text3).lineLimit(1)
            }

            if let fact = c.fact?.label {
                Text(fact).textStyle(.secondary, Palette.text3).padding(.top, 8)
            }

            if let url = c.webURL {
                SourceButton(link: SourceLink(c), url: url)
                    .padding(.top, 12)
            }

            if CaptureFollowUp.notProcessed(c) {
                NotProcessedLine(client: client, captureID: c.id) { item = $0 }
                    .id(c.id)
                    .padding(.top, 10)
            }

            if let hit = app.matchedSource, hit.id == c.id, let anchor = hit.sourceAnchor {
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text(anchor.label).textStyle(.label, Palette.text2)
                        PassageLink(hit: hit)
                    }
                    Text(hit.snippet).textStyle(.body).textSelection(.enabled)
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Palette.raised, in: RoundedRectangle(cornerRadius: 10))
                .padding(.top, 14)
            }
            whyBlock(c)
            connectedBlock(c)
            activityBlock(c)
        }
    }

    @ViewBuilder private func title(_ c: CaptureFrontmatter) -> some View {
        if editingTitle {
            TextField("Title", text: $titleDraft, axis: .vertical)
                .textFieldStyle(.plain)
                .textStyle(.heading)
                .onSubmit { saveTitle(c) }
                .onKeyPress(.escape) {
                    editingTitle = false
                    return .handled
                }
        } else {
            Text(c.displayTitle)
                .textStyle(.cardTitle)
                .fixedSize(horizontal: false, vertical: true)
                .onTapGesture(count: 2) {
                    titleDraft = c.title
                    editingTitle = true
                }
                .help("Double-click to rename")
        }
    }

    private func saveTitle(_ c: CaptureFrontmatter) {
        let t = titleDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        editingTitle = false
        guard !t.isEmpty, t != c.title else { return }
        Task { _ = try? await client.updateCapture(id: c.id, patch: CapturePatch(title: t)) }
    }

    private func whyBlock(_ c: CaptureFrontmatter) -> some View {
        Block(
            title: "Why you saved it",
            action: editingWhy
                ? nil
                : (
                    Icon.edit, "Edit",
                    {
                        whyDraft = c.intent
                        editingWhy = true
                        DispatchQueue.main.async { whyFocused = true }
                    }
                )
        ) {
            if editingWhy {
                VStack(alignment: .trailing, spacing: 8) {
                    TextField("Why this matters, in your words", text: $whyDraft, axis: .vertical)
                        .textFieldStyle(.plain)
                        .textStyle(.body)
                        .lineLimit(2...8)
                        .focused($whyFocused)
                        .padding(8)
                        .ringed(Palette.panel, radius: Radius.control, ring: Palette.line2)
                        .onKeyPress(.escape) {
                            editingWhy = false
                            return .handled
                        }
                    HStack(spacing: 6) {
                        Button("Cancel") { editingWhy = false }.buttonStyle(.outlineSmall)
                        Button("Save") { saveWhy(c) }.buttonStyle(.primarySmall).keyboardShortcut(.return, modifiers: .command)
                    }
                }
            } else if c.hasIntent {
                Text(c.intent).textStyle(.body).lineSpacing(3).fixedSize(horizontal: false, vertical: true)
            } else if let summary = c.summary, !Self.repeatsTitle(summary, c.title) {
                Text(summary).textStyle(.body, Palette.text2).lineSpacing(3).fixedSize(horizontal: false, vertical: true)
            } else {
                Text("Add a note about why you saved this.").textStyle(.body, Palette.text3)
            }
        }
    }

    static func repeatsTitle(_ summary: String, _ title: String) -> Bool {
        let a = summary.lowercased().trimmingCharacters(in: .whitespacesAndNewlines.union(.punctuationCharacters))
        let b = title.lowercased().trimmingCharacters(in: .whitespacesAndNewlines.union(.punctuationCharacters))
        return !b.isEmpty && (a.hasPrefix(b) || b.hasPrefix(a))
    }

    private func saveWhy(_ c: CaptureFrontmatter) {
        editingWhy = false
        let text = whyDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text != c.intent else { return }
        Task { _ = try? await client.updateCapture(id: c.id, patch: CapturePatch(intent: text)) }
    }

    private func connectedBlock(_ c: CaptureFrontmatter) -> some View {
        Block(title: "Connected to", action: (Icon.plus, "Connect to another save", { addingLink = true })) {
            VStack(spacing: 5) {
                let shown = related.filter { $0.explicitLink != nil || ($0.similarity ?? 0) > 0.55 }.prefix(5)
                if shown.isEmpty {
                    Text("No connections yet.")
                        .textStyle(.secondary, Palette.text3)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                ForEach(Array(shown)) { rel in
                    ConnectionRow(app: app, related: rel) {
                        Task { try? await client.removeLink(from: c.id, to: rel.hit.id) }
                    }
                }
            }
        }
        .popover(isPresented: $addingLink, arrowEdge: .leading) {
            LinkPicker(client: client, excluding: c.id) { target in
                addingLink = false
                Task { try? await client.addLink(from: c.id, to: target) }
            }
        }
    }

    private func activityBlock(_ c: CaptureFrontmatter) -> some View {
        Block(title: "Agent activity", action: nil) {
            VStack(alignment: .leading, spacing: 0) {
                let events = activity(c)
                if events.isEmpty {
                    Text("No agent has used this yet.").textStyle(.secondary, Palette.text3)
                }
                ForEach(Array(events.enumerated()), id: \.offset) { _, event in
                    HStack(spacing: 9) {
                        Dot(color: event.agent ? Palette.accent : Palette.text3)
                        if let url = event.url {
                            Button {
                                NSWorkspace.shared.open(url)
                            } label: {
                                Text(event.text).textStyle(.secondary, event.agent ? Palette.accent : Palette.text2)
                            }
                            .buttonStyle(PlainPressStyle())
                        } else {
                            Text(event.text).textStyle(.secondary, event.agent ? Palette.accent : Palette.text2)
                        }
                    }
                    .padding(.vertical, 3)
                }
            }
        }
    }

    private struct Activity {
        let text: String
        let agent: Bool
        var url: URL? = nil
    }

    private func activity(_ c: CaptureFrontmatter) -> [Activity] {
        var out: [Activity] = []
        for h in c.handoffs.sorted(by: { $0.startedAt > $1.startedAt }) {
            out.append(
                Activity(
                    text: "Handed to \(HandoffTarget.named(h.harness)), \(When.long(h.startedAt).lowercased())", agent: true,
                    url: h.threadURL.flatMap(URL.init(string:))))
        }
        let matchingReads = reads?.captureID == c.id ? reads : nil
        let agentReads = matchingReads?.agentReads ?? 0
        if agentReads > 0 {
            let times = agentReads == 1 ? "once" : "\(agentReads) times"
            if let agent = matchingReads?.lastAgent.flatMap(AgentCatalog.displayName(agent:)) {
                out.append(Activity(text: agentReads == 1 ? "Read once by \(agent)" : "Read \(times), last by \(agent)", agent: true))
            } else {
                out.append(Activity(text: "Read by an agent \(times)", agent: true))
            }
        }
        let autoLinks = c.links.filter { $0.source == "auto" }.count
        let agentLinks = c.links.filter { $0.source == "agent" }.count
        if agentLinks > 0 { out.append(Activity(text: "An agent linked \(agentLinks) \(agentLinks == 1 ? "save" : "saves")", agent: true)) }
        if autoLinks > 0 { out.append(Activity(text: "That Thing linked \(autoLinks) \(autoLinks == 1 ? "save" : "saves")", agent: false)) }
        if c.space != "inbox" { out.append(Activity(text: "Filed under \(app.spaceName(c.space))", agent: false)) }
        if c.enrichmentStatus == "pending" { out.append(Activity(text: "Reading the page", agent: false)) }
        return out
    }
}

private struct SourceLink {
    let icon: Icon
    let label: String
    let domain: String?

    init(_ c: CaptureFrontmatter) {
        let host = (c.webURL?.host ?? c.displayDomain ?? "").lowercased()
        let isYouTube = Self.matchesHost(host, domain: "youtube.com") || Self.matchesHost(host, domain: "youtu.be")
        let isX = Self.matchesHost(host, domain: "x.com") || Self.matchesHost(host, domain: "twitter.com")
        switch true {
        case isYouTube: (icon, label, domain) = (.video, "Watch on YouTube", nil)
        case LibraryKind(type: c.type) == .videos: (icon, label, domain) = (.video, "Watch video", c.displayDomain)
        case isX || c.kind == .tweet: (icon, label, domain) = (.link, "Open on X", nil)
        case c.kind == .article: (icon, label, domain) = (.article, "Read article", c.displayDomain)
        default: (icon, label, domain) = (.globe, "Open link", c.displayDomain)
        }
    }

    private static func matchesHost(_ host: String, domain: String) -> Bool {
        host == domain || host.hasSuffix("." + domain)
    }

    var help: String { domain.map { "\(label) on \($0)" } ?? label }
}

private struct SourceButton: View {
    let link: SourceLink
    let url: URL

    var body: some View {
        Button {
            NSWorkspace.shared.open(url)
        } label: {
            HStack(spacing: 7) {
                IconView(link.icon, size: 14)
                Text(link.label)
                if let domain = link.domain {
                    Text(domain).foregroundStyle(Palette.text3).lineLimit(1).truncationMode(.middle)
                }
                IconView(.arrowUpRight, size: 13).foregroundStyle(Palette.text2)
            }
        }
        .buttonStyle(.outline)
        .pointingHandCursor()
        .help(url.absoluteString)
    }
}

private struct Thumbnail: View {
    let url: URL
    let source: URL?
    let isVideo: Bool
    let help: String
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
        let image = CachedImage(url: url) { Palette.raised }
            .frame(maxWidth: .infinity)
            .frame(height: 150)
            .overlay { if source != nil, hovering { Color.black.opacity(0.12) } }
            .overlay { if isVideo, source != nil { PlayBadge(hovering: hovering) } }
            .clipShape(shape)
            .overlay(shape.strokeBorder(Palette.line, lineWidth: 1))
            .animation(Motion.shift, value: hovering)

        if let source {
            Button {
                NSWorkspace.shared.open(source)
            } label: {
                image
            }
            .buttonStyle(PlainPressStyle())
            .onHover { hovering = $0 }
            .pointingHandCursor()
            .help(help)
            .accessibilityLabel(Text(help))
        } else {
            image
        }
    }
}

private struct PlayBadge: View {
    let hovering: Bool

    var body: some View {
        ZStack {
            Circle().fill(Color.black.opacity(hovering ? 0.62 : 0.5))
            Circle().strokeBorder(Color.white.opacity(0.22), lineWidth: 1)
            PlayTriangle()
                .fill(Color.white)
                .frame(width: 13, height: 15)
                .offset(x: 1.5)
        }
        .frame(width: 44, height: 44)
        .shadow(color: .black.opacity(0.25), radius: 8, y: 2)
        .scaleEffect(hovering ? 1.06 : 1)
    }
}

private struct PlayTriangle: Shape {
    func path(in rect: CGRect) -> Path {
        var p = Path()
        p.move(to: CGPoint(x: rect.minX, y: rect.minY))
        p.addLine(to: CGPoint(x: rect.maxX, y: rect.midY))
        p.addLine(to: CGPoint(x: rect.minX, y: rect.maxY))
        p.closeSubpath()
        return p
    }
}

extension View {
    /// The pointing hand over something that opens a link. `.pointerStyle(.link)` needs macOS 15.
    fileprivate func pointingHandCursor() -> some View {
        modifier(PointingHandCursor())
    }
}

private struct PointingHandCursor: ViewModifier {
    @State private var pushed = false

    func body(content: Content) -> some View {
        content
            .onHover { inside in
                if inside, !pushed {
                    NSCursor.pointingHand.push()
                    pushed = true
                }
                if !inside, pushed {
                    NSCursor.pop()
                    pushed = false
                }
            }
            .onDisappear {
                if pushed {
                    NSCursor.pop()
                    pushed = false
                }
            }
    }
}

private struct Block<Content: View>: View {
    let title: String
    let action: (Icon, String, () -> Void)?
    @ViewBuilder var content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text(title).textStyle(.bodyMedium)
                Spacer()
                if let action {
                    Button(action: action.2) {
                        IconView(action.0, size: 14).foregroundStyle(Palette.text2).frame(width: 18, height: 18)
                    }
                    .buttonStyle(PlainPressStyle())
                    .help(action.1)
                }
            }
            content()
        }
        .padding(.top, 24)
    }
}

private struct ConnectionRow: View {
    @ObservedObject var app: AppModel
    let related: RelatedHit
    let remove: () -> Void
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 8) {
            KindIcon(kind: LibraryKind(type: related.hit.type), size: 14)
            Text(related.hit.displayTitle).textStyle(.secondary).lineLimit(1).frame(maxWidth: .infinity, alignment: .leading)
            if hovering, related.explicitLink != nil {
                Button(action: remove) { IconView(.close, size: 12).foregroundStyle(Palette.text3) }
                    .buttonStyle(PlainPressStyle())
                    .help("Remove this connection")
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .ringed(Palette.ground, radius: Radius.control)
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onTapGesture { app.selectedCaptureID = related.hit.id }
    }
}

private struct AreaPicker: View {
    @ObservedObject var app: AppModel
    let capture: CaptureFrontmatter

    var body: some View {
        Menu {
            ForEach(app.client.status?.spaceCounts ?? []) { space in
                Button(space.name) {
                    Task { _ = try? await app.client.updateCapture(id: capture.id, patch: CapturePatch(space: space.slug)) }
                }
            }
        } label: {
            HStack(spacing: 6) {
                Dot(color: Palette.area(capture.space))
                Text(app.spaceName(capture.space)).textStyle(.secondary, Palette.text2).lineLimit(1)
                Image(systemName: "chevron.down").font(.system(size: 9)).foregroundStyle(Palette.text3)
            }
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .help("Move to another area")
    }
}

private struct LinkPicker: View {
    let client: DaemonClient
    let excluding: String
    let pick: (String) -> Void
    @State private var query = ""
    @State private var hits: [SearchHit] = []

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Find a save", text: $query)
                .textFieldStyle(.plain)
                .textStyle(.body)
                .padding(8)
                .ringed(Palette.panel, radius: Radius.control, ring: Palette.line2)
            ForEach(hits.filter { $0.id != excluding }.prefix(6)) { hit in
                Button {
                    pick(hit.id)
                } label: {
                    HStack(spacing: 8) {
                        KindIcon(kind: LibraryKind(type: hit.type), size: 14)
                        Text(hit.displayTitle).textStyle(.secondary).lineLimit(1)
                        Spacer()
                    }
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
                }
                .buttonStyle(PlainPressStyle())
            }
        }
        .padding(12)
        .frame(width: 280)
        .task(id: query) {
            try? await Task.sleep(for: .milliseconds(120))
            guard !Task.isCancelled else { return }
            let fetched = (try? await client.fetchCaptures(CaptureQuery(text: query, limit: 8))) ?? []
            guard !Task.isCancelled else { return }
            hits = fetched
        }
    }
}
