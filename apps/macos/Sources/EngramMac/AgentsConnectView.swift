import SwiftUI

/// An AI agent Engram can register its MCP server with.
struct AgentInfo: Identifiable {
    let slug: String
    let name: String
    let symbol: String
    let blurb: String

    var id: String { slug }
}

enum AgentCatalog {
    /// The agents shown even before the daemon has scanned for them.
    static let supported: [AgentInfo] = [
        AgentInfo(slug: "claude-desktop", name: "Claude Desktop", symbol: "macwindow", blurb: "Anthropic"),
        AgentInfo(slug: "claude-code", name: "Claude Code", symbol: "terminal.fill", blurb: "Anthropic"),
        AgentInfo(slug: "cursor", name: "Cursor", symbol: "cursorarrow.rays", blurb: "Anysphere"),
        AgentInfo(slug: "codex", name: "Codex", symbol: "chevron.left.forwardslash.chevron.right", blurb: "OpenAI"),
        AgentInfo(slug: "windsurf", name: "Windsurf", symbol: "wind", blurb: "Cognition"),
        AgentInfo(slug: "opencode", name: "OpenCode", symbol: "curlybraces", blurb: "Open source"),
        AgentInfo(slug: "antigravity", name: "Antigravity", symbol: "atom", blurb: "Google"),
    ]

    static func slug(fromName name: String) -> String {
        name.lowercased()
            .components(separatedBy: CharacterSet.alphanumerics.inverted)
            .filter { !$0.isEmpty }
            .joined(separator: "-")
    }

    /// Compares slugs without case or punctuation, so `ClaudeCode` matches `claude-code`.
    static func key(_ slug: String) -> String {
        slug.lowercased().filter { $0.isLetter || $0.isNumber }
    }
}

/// A catalog entry joined with what the daemon found on this machine.
private struct AgentEntry: Identifiable {
    let info: AgentInfo
    let report: HarnessReport?

    var id: String { info.slug }
    var isDetected: Bool { report?.detected == true }
    var isConnected: Bool { report?.isEngramConnected == true }
}

struct AgentsConnectView: View {
    @ObservedObject var client: DaemonClient
    @ObservedObject var router: AppRouter

    @State private var connecting: Set<String> = []
    @State private var errors: [String: String] = [:]
    @State private var isRefreshing = false
    @State private var snippet: SnippetKind = .http
    @State private var copied: String?

    private enum SnippetKind: String, CaseIterable, Identifiable {
        case http = "HTTP"
        case stdio = "Stdio"

        var id: String { rawValue }
    }

    var body: some View {
        VStack(spacing: 0) {
            titlebar
            Theme.hairline.frame(height: 1)
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    intro
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 250, maximum: 380), spacing: 10)], spacing: 10) {
                        ForEach(entries) { entry in
                            AgentCard(
                                entry: entry,
                                isConnecting: connecting.contains(entry.info.slug) || connecting.contains("all"),
                                error: errors[entry.info.slug]
                            ) {
                                connect(entry.info.slug)
                            }
                        }
                    }
                    remoteCard
                }
                .padding(.horizontal, 28)
                .padding(.top, 22)
                .padding(.bottom, 36)
                .frame(maxWidth: 1080, alignment: .leading)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.streamBackground)
        .task {
            await client.fetchScan()
        }
    }

    /// The page title and its actions live in the titlebar strip, level with the traffic lights.
    private var titlebar: some View {
        TitlebarStrip(horizontalPadding: 14) {
            SidebarRevealControls(router: router)
            Text("Connect Agents")
                .font(.system(size: 14, weight: .semibold))
                .allowsHitTesting(false)
            Spacer(minLength: 8)
            IconButton(symbol: "arrow.clockwise", help: "Scan for agents again", isBusy: isRefreshing, size: 26) {
                Task {
                    isRefreshing = true
                    await client.fetchScan()
                    isRefreshing = false
                }
            }
            Button {
                connect("all")
            } label: {
                HStack(spacing: 5) {
                    if connecting.contains("all") {
                        ProgressView().controlSize(.small).scaleEffect(0.7).frame(width: 12, height: 12)
                    }
                    Text(pendingCount == 0 ? "All Connected" : "Connect All (\(pendingCount))")
                }
            }
            .buttonStyle(PrimaryButtonStyle())
            .disabled(pendingCount == 0 || !connecting.isEmpty)
            .help("Connect every agent found on this Mac")
        }
    }

    private var intro: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("One memory for every agent you use. Connecting adds Engram's MCP server to the agent's config, so it can recall and save captures.")
                .font(.system(size: 13))
                .lineSpacing(2)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 560, alignment: .leading)
            if let error = errors["all"] {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(Theme.danger)
            }
        }
    }

    private var remoteCard: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 12) {
                Image(systemName: "network")
                    .font(.system(size: 14, weight: .regular))
                    .foregroundStyle(.secondary)
                    .frame(width: 32, height: 32)
                    .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                VStack(alignment: .leading, spacing: 2) {
                    Text("Remote / HTTP MCP")
                        .font(.system(size: 13.5, weight: .semibold))
                    Text("For any other MCP client. Point it at the endpoint, or paste the config.")
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }

            HStack(spacing: 8) {
                Text(client.mcpEndpoint)
                    .font(.system(size: 12.5, design: .monospaced))
                    .textSelection(.enabled)
                    .lineLimit(1)
                Spacer(minLength: 8)
                copyButton("Copy URL", value: client.mcpEndpoint)
            }
            .padding(.leading, 12)
            .padding(.trailing, 6)
            .frame(height: 36)
            .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Picker("Transport", selection: $snippet) {
                        ForEach(SnippetKind.allCases) { Text($0.rawValue).tag($0) }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .fixedSize()
                    Spacer()
                    copyButton("Copy JSON", value: snippetText)
                }
                Text(snippetText)
                    .font(.system(size: 12, design: .monospaced))
                    .lineSpacing(3)
                    .textSelection(.enabled)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
        }
        .padding(16)
        .background(Theme.cardFill, in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous).strokeBorder(Theme.hairline, lineWidth: 1)
        }
    }

    private func copyButton(_ title: String, value: String) -> some View {
        Button {
            Clipboard.copy(value)
            withAnimation(.easeOut(duration: 0.12)) { copied = title }
            Task {
                try? await Task.sleep(for: .seconds(1.4))
                withAnimation(.easeOut(duration: 0.12)) {
                    if copied == title { copied = nil }
                }
            }
        } label: {
            Label(copied == title ? "Copied" : title, systemImage: copied == title ? "checkmark" : "doc.on.doc")
        }
        .buttonStyle(SoftButtonStyle(tint: copied == title ? Theme.success : .primary))
    }

    // MARK: - Data

    private var snippetText: String {
        switch snippet {
        case .http:
            """
            {
              "mcpServers": {
                "engram": {
                  "type": "http",
                  "url": "\(client.mcpEndpoint)"
                }
              }
            }
            """
        case .stdio:
            """
            {
              "mcpServers": {
                "engram": {
                  "command": "\(DaemonClient.locateEngramBinary()?.path ?? "engram")",
                  "args": ["mcp"]
                }
              }
            }
            """
        }
    }

    /// The supported agents in catalog order, then anything else the daemon reports.
    private var entries: [AgentEntry] {
        let reports = client.scan?.harnesses ?? []
        func report(for info: AgentInfo) -> HarnessReport? {
            reports.first {
                AgentCatalog.key($0.slug) == AgentCatalog.key(info.slug)
                    || AgentCatalog.key($0.displayName) == AgentCatalog.key(info.name)
            }
        }
        var entries = AgentCatalog.supported.map { AgentEntry(info: $0, report: report(for: $0)) }
        let known = Set(entries.compactMap { $0.report?.slug })
        for extra in reports where !known.contains(extra.slug) {
            let info = AgentInfo(
                slug: extra.slug, name: extra.displayName.isEmpty ? extra.slug : extra.displayName,
                symbol: "cpu", blurb: "MCP client"
            )
            entries.append(AgentEntry(info: info, report: extra))
        }
        return entries
    }

    private var pendingCount: Int {
        entries.filter { $0.isDetected && !$0.isConnected }.count
    }

    private func connect(_ slug: String) {
        connecting.insert(slug)
        errors[slug] = nil
        Task {
            do {
                try await client.registerMcp(harness: slug)
            } catch {
                errors[slug] = error.localizedDescription
            }
            connecting.remove(slug)
        }
    }
}

private struct AgentCard: View {
    let entry: AgentEntry
    let isConnecting: Bool
    let error: String?
    let connect: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 11) {
                Image(systemName: entry.info.symbol)
                    .font(.system(size: 14, weight: .regular))
                    .foregroundStyle(entry.isDetected ? .primary : .tertiary)
                    .frame(width: 32, height: 32)
                    .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                VStack(alignment: .leading, spacing: 2) {
                    Text(entry.info.name)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(entry.isDetected ? .primary : .secondary)
                        .lineLimit(1)
                    Text(entry.info.blurb)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer(minLength: 4)
                statusBadge
            }

            Text(detailLine)
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(error == nil ? AnyShapeStyle(.tertiary) : AnyShapeStyle(Theme.danger))
                .lineLimit(1)
                .truncationMode(.middle)
                .help(error ?? entry.report?.rootDir ?? "")

            action
        }
        .padding(14)
        .background(Theme.cardFill, in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous)
                .strokeBorder(Theme.hairline, lineWidth: 1)
        }
    }

    /// A status dot and a word. Only "Connected" gets a color.
    private var statusBadge: some View {
        HStack(spacing: 5) {
            Circle()
                .fill(entry.isConnected ? Theme.success : Color.primary.opacity(entry.isDetected ? 0.35 : 0.15))
                .frame(width: 6, height: 6)
            Text(entry.isConnected ? "Connected" : (entry.isDetected ? "Detected" : "Not found"))
                .font(.system(size: 11))
                .foregroundStyle(entry.isDetected ? .secondary : .tertiary)
        }
        .fixedSize()
    }

    private var detailLine: String {
        if let error { return error }
        if let root = entry.report?.rootDir, !root.isEmpty {
            return root.replacingOccurrences(of: NSHomeDirectory(), with: "~")
        }
        return "Not installed on this Mac"
    }

    @ViewBuilder
    private var action: some View {
        if entry.isConnected {
            Button(action: connect) {
                label("Reconnect", symbol: "arrow.triangle.2.circlepath")
            }
            .buttonStyle(SoftButtonStyle())
            .disabled(isConnecting)
            .help("Write Engram's MCP entry to this agent's config again")
        } else if entry.isDetected {
            Button(action: connect) {
                label("Connect", symbol: "plus")
            }
            .buttonStyle(SoftButtonStyle())
            .disabled(isConnecting)
            .help("Add Engram's MCP server to this agent's config")
        } else {
            Text("Install it, then scan again.")
                .font(.system(size: 11.5))
                .foregroundStyle(.tertiary)
                .frame(height: 24)
        }
    }

    private func label(_ title: String, symbol: String) -> some View {
        HStack(spacing: 5) {
            if isConnecting {
                ProgressView().controlSize(.small).scaleEffect(0.7).frame(width: 12, height: 12)
            } else {
                Image(systemName: symbol).font(.system(size: 9.5, weight: .semibold))
            }
            Text(title)
        }
    }
}
