import AppKit
import SwiftUI

struct AgentsPane: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @State private var harnesses: [HarnessStatus] = []
    @State private var readsBySlug: [String: Int] = [:]
    @State private var unattributedReads = 0
    @State private var busy: String?
    @State private var showingAccess = false
    @State private var rechecking = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            RemoteMCPView(vault: client.status?.vaultDir)
            SettingRow(title: "MCP permissions", detail: "Limit access to saves and review recent reads") {
                Button("Manage…") { showingAccess = true }
                    .buttonStyle(.outlineSmall)
                    .disabled(client.status?.supportsScopedRecall != true)
            }
            .sheet(isPresented: $showingAccess) {
                if let status = client.status {
                    AgentAccessView(status: status, profiles: rows.filter(\.usesMcp).map(\.id))
                }
            }
            ForEach(rows) { row in
                SettingRow(title: row.name, detail: row.detail) {
                    trailing(for: row)
                }
            }
            T3CodeSetupRow(client: client, harnesses: $harnesses) { message, ok in
                app.show(message, dot: ok ? Palette.ok : nil)
                Task { await app.ask.loadHarnesses() }
            }
            if unattributedReads > 0 {
                SettingRow(
                    title: "Unattributed reads",
                    detail: "Earlier reads before per-agent tracking, or from other MCP clients"
                ) {
                    RowValue("\(unattributedReads.formatted()) \(unattributedReads == 1 ? "read" : "reads")")
                }
            }
            SettingRow(title: "Sign-in", detail: "Signed in to Claude Code or Codex just now? Check again.") {
                Button(rechecking ? "Checking…" : "Recheck") { recheck() }
                    .buttonStyle(.outlineSmall)
                    .disabled(rechecking)
            }
        }
        .task {
            harnesses = (try? await client.fetchHarnessStatus(recheck: false)) ?? []
        }
        .task(id: client.revision) { await loadReads() }
    }

    @ViewBuilder private func trailing(for row: AgentRow) -> some View {
        if busy == row.id {
            ProgressView().controlSize(.small)
        } else if !row.usesMcp {
            EmptyView()
        } else if row.connected {
            Toggle("", isOn: Binding(get: { true }, set: { _ in disconnect(row) }))
                .toggleStyle(QuietToggleStyle())
        } else if row.detected {
            Button("Connect") { connect(row) }.buttonStyle(.outlineSmall)
        }
    }

    private struct AgentRow: Identifiable {
        let id: String
        let name: String
        let detected: Bool
        let connected: Bool
        var usesMcp = true
        let detail: String
    }

    private var rows: [AgentRow] {
        let scanned = client.scan?.harnesses ?? []
        let order = AgentCatalog.supported.map(\.slug)
        return
            scanned
            .sorted { a, b in
                if a.detected != b.detected { return a.detected }
                return (order.firstIndex(of: a.slug) ?? 99) < (order.firstIndex(of: b.slug) ?? 99)
            }
            .map { report -> AgentRow in
                let status = harnesses.first { $0.id == HarnessID.status(forScan: report.slug) }
                return AgentRow(
                    id: report.slug,
                    name: report.displayName,
                    detected: report.detected,
                    connected: report.isEngramConnected,
                    detail: detail(report: report, status: status)
                )
            }
    }

    private func detail(report: HarnessReport, status: HarnessStatus?) -> String {
        guard report.detected else { return "Not found on this Mac" }
        var parts: [String] = []
        parts.append(report.isEngramConnected ? "Connected" : "Found, not connected")
        if let reads = readsBySlug[report.slug], reads > 0 {
            parts.append("\(reads.formatted()) \(reads == 1 ? "read" : "reads")")
        }
        if let status, status.supportsHandoff, status.installed {
            parts.append(status.authState == "authenticated" ? "Can take hand-offs" : "Sign in to take hand-offs")
        }
        return parts.joined(separator: " · ")
    }

    private func loadReads() async {
        guard let activity = try? await client.fetchActivity(limit: 1000) else { return }
        var totals: [String: Int] = [:]
        var unattributed = 0
        for row in activity where row.agentReads > 0 {
            var attributed = 0
            for (agent, count) in row.agentCounts where count > 0 {
                if let slug = AgentCatalog.slug(forAgent: agent) {
                    totals[slug, default: 0] += count
                    attributed += count
                }
            }
            if row.agentReads > attributed {
                unattributed += row.agentReads - attributed
            }
        }
        if totals != readsBySlug { readsBySlug = totals }
        if unattributed != unattributedReads { unattributedReads = unattributed }
    }

    private func connect(_ row: AgentRow) {
        busy = row.id
        Task {
            defer { busy = nil }
            do {
                try await client.registerMcp(harness: row.id)
                app.show("\(row.name) can now read your brain", dot: Palette.ok)
            } catch {
                app.show("Couldn't connect \(row.name). \(error.localizedDescription)")
            }
        }
    }

    private func disconnect(_ row: AgentRow) {
        busy = row.id
        Task {
            defer { busy = nil }
            do {
                try await client.unregisterMcp(harness: row.id)
                app.show("\(row.name) no longer reads your brain", dot: Palette.ok)
            } catch {
                app.show("Couldn't disconnect \(row.name). \(error.localizedDescription)")
            }
        }
    }

    private func recheck() {
        rechecking = true
        Task {
            defer { rechecking = false }
            do {
                harnesses = try await client.fetchHarnessStatus(recheck: true)
                await client.fetchScan()
            } catch {
                app.show("Couldn't check sign-in. \(error.localizedDescription)")
            }
        }
    }
}

struct T3CodeSetupRow: View {
    @ObservedObject var client: DaemonClient
    @Binding var harnesses: [HarnessStatus]
    var onFeedback: ((String, Bool) -> Void)? = nil

    @State private var editing = false
    @State private var urlDraft = ""
    @State private var configuredURL: String?
    @State private var saving = false
    @State private var error: String?

    private var status: HarnessStatus? { harnesses.first { $0.id == "t3-code" } }
    private var appPresent: Bool { T3CodeApp.isInstalledOnMac }
    private var hasSavedURL: Bool { configuredURL?.isEmpty == false }
    private var isConfigured: Bool { status?.installed == true || hasSavedURL }
    private var canSaveURL: Bool {
        !urlDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !saving
    }

    private var detail: String {
        if saving {
            return "Checking connection…"
        }
        if let status, status.installed {
            let viaEnv = !hasSavedURL
            if status.authState == "authenticated" {
                return viaEnv
                    ? "Connected via environment · Threads can be started from Ask"
                    : "Connected · Threads can be started from Ask"
            }
            if let note = status.authDetail, !note.isEmpty {
                return viaEnv ? "Configured via environment · \(note)" : "Configured · \(note)"
            }
            return viaEnv
                ? "Configured via environment · Threads can be started from Ask"
                : "Configured · Threads can be started from Ask"
        }
        if appPresent {
            return "Found on this Mac · Paste its MCP URL to start threads from Ask"
        }
        return "Not found on this Mac"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "T3 Code", detail: detail) {
                if saving {
                    ProgressView().controlSize(.small)
                } else if isConfigured {
                    Button(editing ? "Close" : "Edit") {
                        error = nil
                        editing.toggle()
                    }
                    .buttonStyle(.outlineSmall)
                } else {
                    Button(editing ? "Close" : (appPresent ? "Connect" : "Set URL")) {
                        error = nil
                        editing.toggle()
                    }
                    .buttonStyle(.outlineSmall)
                }
            }
            if editing {
                VStack(alignment: .leading, spacing: 8) {
                    Text("T3 Code MCP URL").textStyle(.secondary, Palette.text2)
                    TextField("http://127.0.0.1:3773/mcp", text: $urlDraft)
                        .textFieldStyle(.plain)
                        .textStyle(.body)
                        .padding(.horizontal, 10)
                        .frame(height: 30)
                        .ringed(Palette.panel, radius: 8, ring: Palette.line2)
                        .onSubmit {
                            if canSaveURL { save(url: urlDraft) }
                        }
                    HStack(spacing: 8) {
                        Button("Save") { save(url: urlDraft) }
                            .buttonStyle(.primarySmall)
                            .disabled(!canSaveURL)
                        if hasSavedURL {
                            Button("Clear saved URL") { save(url: "") }
                                .buttonStyle(.outlineSmall)
                                .disabled(saving)
                        }
                        Button("Cancel") {
                            urlDraft = configuredURL ?? ""
                            error = nil
                            editing = false
                        }
                        .buttonStyle(.outlineSmall)
                    }
                    if let error {
                        Text(error).textStyle(.secondary, Palette.accent)
                    }
                }
                .padding(.bottom, 14)
            }
        }
        .task { await loadConfiguredURL() }
    }

    private func loadConfiguredURL() async {
        guard let url = (try? await client.fetchSettings())?.agentBridge.t3CodeMcpURL else { return }
        configuredURL = url
        if !editing { urlDraft = url }
    }

    private func save(url raw: String) {
        guard !saving else { return }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        saving = true
        error = nil
        Task {
            defer { saving = false }
            do {
                let updated = try await client.patchAgentBridge(t3CodeMcpURL: trimmed)
                configuredURL = updated.agentBridge.t3CodeMcpURL
                urlDraft = configuredURL ?? ""
                harnesses.removeAll { $0.id == "t3-code" }
                let rechecked = try? await client.fetchHarnessStatus(recheck: true)
                if let rechecked {
                    harnesses = rechecked
                }
                editing = false
                let stillActiveFromEnv = rechecked?.first { $0.id == "t3-code" }?.installed == true
                let msg: String
                if trimmed.isEmpty {
                    msg =
                        stillActiveFromEnv
                        ? "Cleared saved URL · still active via ENGRAM_T3_MCP_URL"
                        : "Cleared T3 Code MCP URL"
                } else {
                    msg = "Saved T3 Code MCP URL"
                }
                onFeedback?(msg, true)
            } catch {
                self.error = error.localizedDescription
                onFeedback?("Couldn't update T3 Code. \(error.localizedDescription)", false)
            }
        }
    }
}

enum HarnessID {
    static func status(forScan slug: String) -> String {
        slug == "claude-code" ? "claude" : slug
    }
}
