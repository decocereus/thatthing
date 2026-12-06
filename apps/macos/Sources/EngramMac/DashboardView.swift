import SwiftUI

enum SidebarSection: Hashable {
    case brain(space: String)
    case harnesses
    case sync
}

struct DashboardView: View {
    @ObservedObject var client: DaemonClient
    let onQuickCapture: () -> Void

    @State private var selection: SidebarSection? = .brain(space: "all")
    @State private var searchQuery: String = ""
    @State private var syncPassphrase: String = ""
    @State private var syncMessage: String?

    var body: some View {
        NavigationSplitView {
            List(selection: $selection) {
                Section("Second Brain") {
                    Label {
                        HStack {
                            Text("All Captures")
                            Spacer()
                            Text("\(client.status?.capture_count ?? 0)")
                                .foregroundStyle(.secondary)
                                .font(.caption)
                        }
                    } icon: {
                        Image(systemName: "tray.full")
                    }
                    .tag(SidebarSection.brain(space: "all"))

                    ForEach(client.status?.space_counts ?? []) { sp in
                        Label {
                            HStack {
                                Text(sp.name)
                                Spacer()
                                Text("\(sp.count)")
                                    .foregroundStyle(.secondary)
                                    .font(.caption)
                            }
                        } icon: {
                            Image(systemName: iconForSpace(sp.slug))
                        }
                        .tag(SidebarSection.brain(space: sp.slug))
                    }
                }

                Section("Agent Setup") {
                    Label("Harnesses & Drift", systemImage: "cpu")
                        .tag(SidebarSection.harnesses)
                    Label("E2EE Sync", systemImage: "arrow.triangle.2.circlepath.circle")
                        .tag(SidebarSection.sync)
                }

                if !ContextGrabber.hasAccessibilityPermission {
                    Section("Universal Capture") {
                        Button {
                            ContextGrabber.requestAccessibilityPermission()
                        } label: {
                            Label("Enable Accessibility", systemImage: "hand.raised.circle")
                        }
                        .buttonStyle(.borderless)
                        .help("Allows capturing URLs & selected text from Firefox, Zen, Slack, Notion, Obsidian, and PDFs.")
                    }
                }
            }
            .listStyle(.sidebar)
            .navigationSplitViewColumnWidth(min: 200, ideal: 220)
        } detail: {
            Group {
                switch selection {
                case .brain(let space):
                    brainView(space: space)
                case .harnesses:
                    harnessesView
                case .sync:
                    syncView
                case nil:
                    brainView(space: "all")
                }
            }
            .toolbar {
                ToolbarItemGroup(placement: .primaryAction) {
                    Button(action: onQuickCapture) {
                        Label("Quick Capture (⌥⌘E)", systemImage: "plus.circle.fill")
                    }
                    Button {
                        Task { await client.refreshAll() }
                    } label: {
                        Label("Refresh", systemImage: "arrow.clockwise")
                    }
                }
            }
        }
        .frame(minWidth: 880, minHeight: 560)
        .task {
            await client.refreshAll()
        }
    }

    // MARK: - Brain View
    private func brainView(space: String) -> some View {
        VStack(spacing: 0) {
            HStack {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                TextField("Search captures by intent, title, or content...", text: $searchQuery)
                    .textFieldStyle(.plain)
                    .onChange(of: searchQuery) { _, newValue in
                        Task { await client.fetchCaptures(query: newValue, space: space) }
                    }
                if !searchQuery.isEmpty {
                    Button("Clear") { searchQuery = "" }
                        .buttonStyle(.borderless)
                }
            }
            .padding(10)
            .background(.quaternary.opacity(0.4))

            if client.captures.isEmpty {
                ContentUnavailableView(
                    "No Captures Yet",
                    systemImage: "sparkles",
                    description: Text("Press ⌥⌘E anywhere to save a video, tweet, or link with your intent.")
                )
            } else {
                List(client.captures) { hit in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text(hit.type.uppercased())
                                .font(.caption2.bold())
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(.tint.opacity(0.15), in: Capsule())
                            Text(hit.space)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            Spacer()
                            if let raw = hit.source_url, let url = URL(string: raw) {
                                Link(destination: url) {
                                    Image(systemName: "arrow.up.right.square")
                                }
                            }
                        }

                        Text(hit.title)
                            .font(.headline)

                        if !hit.intent.isEmpty {
                            Text("“\(hit.intent)”")
                                .font(.subheadline)
                                .foregroundStyle(.primary.opacity(0.85))
                        }

                        if !hit.tags.isEmpty {
                            HStack(spacing: 6) {
                                ForEach(hit.tags, id: \.self) { tag in
                                    Text("#\(tag)")
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                    .padding(.vertical, 4)
                }
            }
        }
        .onChange(of: selection) { _, newVal in
            if case .brain(let sp) = newVal {
                Task { await client.fetchCaptures(query: searchQuery, space: sp) }
            }
        }
    }

    // MARK: - Harnesses & Setup View
    private var harnessesView: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                Text("Connected AI Harnesses")
                    .font(.title2.bold())

                // Streamable HTTP MCP card for Grok Bot & remote MCP clients
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 4) {
                        Label("Streamable HTTP MCP (Grok Bot / Remote Agents)", systemImage: "network")
                            .font(.headline)
                        Text("http://127.0.0.1:47821/mcp")
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Copy URL") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString("http://127.0.0.1:47821/mcp", forType: .string)
                    }
                    .controlSize(.small)
                }
                .padding(14)
                .background(.tint.opacity(0.10), in: RoundedRectangle(cornerRadius: 10))

                LazyVGrid(columns: [GridItem(.adaptive(minimum: 260))], spacing: 12) {
                    ForEach(client.scan?.harnesses ?? []) { h in
                        VStack(alignment: .leading, spacing: 8) {
                            HStack {
                                Circle()
                                    .fill(h.detected ? .green : .gray)
                                    .frame(width: 8, height: 8)
                                Text(h.display_name)
                                    .font(.headline)
                                Spacer()
                                if h.detected {
                                    Button("Wire MCP") {
                                        Task { await client.registerMcp(harness: h.display_name.lowercased().replacingOccurrences(of: " ", with: "-")) }
                                    }
                                    .controlSize(.small)
                                }
                            }
                            Text(h.root_dir)
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            HStack(spacing: 14) {
                                Label("\(h.skills.count) skills", systemImage: "wand.and.stars")
                                Label("\(h.mcps.count) MCPs", systemImage: "cable.connector")
                                Label("\(h.plugins.count) plugins", systemImage: "puzzlepiece")
                            }
                            .font(.caption)
                        }
                        .padding(14)
                        .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 10))
                    }
                }

                if let sources = client.scan?.detected_sources, !sources.isEmpty {
                    Text("Detected External Skill Repos (Adopt In-Place)")
                        .font(.title3.bold())
                    ForEach(sources) { src in
                        HStack {
                            VStack(alignment: .leading) {
                                Text(src.path).font(.callout.monospaced())
                                Text("\(src.skill_count) skills • \(src.kind)")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button("Mount Source") {
                                let name = URL(fileURLWithPath: src.path).lastPathComponent
                                Task { await client.mountSource(name: name, path: src.path) }
                            }
                        }
                        .padding(10)
                        .background(.quaternary.opacity(0.25), in: RoundedRectangle(cornerRadius: 8))
                    }
                }

                if let drift = client.scan?.drift, !drift.isEmpty {
                    Text("Cross-Harness Drift (\(drift.count))")
                        .font(.title3.bold())
                    ForEach(drift.prefix(20)) { d in
                        HStack {
                            Text(d.category.uppercased())
                                .font(.caption2.bold())
                                .frame(width: 54)
                                .padding(.vertical, 2)
                                .background(.orange.opacity(0.2), in: Capsule())
                            Text(d.name).font(.callout.bold())
                            Text(d.detail).font(.caption).foregroundStyle(.secondary)
                            Spacer()
                        }
                    }
                }
            }
            .padding(20)
        }
    }

    // MARK: - Sync View
    private var syncView: some View {
        Form {
            Section("Vault & Device") {
                LabeledContent("Vault Directory", value: client.status?.vault_dir ?? "-")
                LabeledContent("Device", value: client.status?.device_name ?? "-")
                LabeledContent("Status", value: client.status?.sync.enabled == true ? "Connected" : "Local-only")
                if let url = client.status?.sync.server_url {
                    LabeledContent("Sync Server", value: url)
                }
                LabeledContent("Last Synced Rev", value: "\(client.status?.sync.last_synced_rev ?? 0)")
                LabeledContent("Pending Local Changes", value: "\(client.status?.sync.pending_changes ?? 0)")
            }

            Section("End-to-End Encrypted Sync") {
                SecureField("Vault Sync Passphrase", text: $syncPassphrase)
                HStack {
                    Button("Sync Now") {
                        Task {
                            do {
                                let rep = try await client.triggerSync(passphrase: syncPassphrase.isEmpty ? nil : syncPassphrase)
                                syncMessage = "Synced rev \(rep.latest_rev): ↓\(rep.pulled) ↑\(rep.pushed) (\(rep.conflicts.count) conflicts)"
                            } catch {
                                syncMessage = "Sync failed: \(error.localizedDescription)"
                            }
                        }
                    }
                    .buttonStyle(.borderedProminent)

                    if let msg = syncMessage {
                        Text(msg).font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
        }
        .formStyle(.grouped)
        .padding()
    }

    private func iconForSpace(_ slug: String) -> String {
        switch slug {
        case "inbox": "tray"
        case "video-editing": "film"
        case "building": "hammer"
        case "agency": "briefcase"
        case "reading": "book"
        default: "folder"
        }
    }
}
