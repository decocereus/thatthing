import SwiftUI

/// One AI app on this Mac, from the scan merged with its rules target.
struct AgentRowInfo: Identifiable, Equatable {
    var id: String { slug }
    let slug: String
    let name: String
    let connected: Bool
    let target: RulesTarget?

    var pasteInto: String? { target?.pasteInto }
    var writable: Bool { target?.file != nil }
}

@MainActor
final class AgentsStepModel: ObservableObject {
    @Published var rules: RulesStatus?
    @Published var rulesOn = true
    @Published var hookOn = true
    @Published var showLines = false
    @Published var applied = false
    @Published var busy = false
    @Published var connecting: Set<String> = []
    @Published var rowErrors: [String: String] = [:]
    @Published var error: String?
    @Published var copied: String?
    @Published var harnesses: [HarnessStatus] = []
    /// Set by previews; live runs read `client.scan`.
    @Published var scanOverride: [HarnessReport]?

    let client: DaemonClient
    let live: Bool

    init(client: DaemonClient, live: Bool) {
        self.client = client
        self.live = live
    }

    var rows: [AgentRowInfo] {
        let order = AgentCatalog.supported.map(\.slug)
        let reports = (scanOverride ?? client.scan?.harnesses ?? []).filter(\.detected)
        var rows = reports.map { report in
            AgentRowInfo(
                slug: report.slug, name: report.displayName, connected: report.isEngramConnected,
                target: rules?.targets.first { $0.harness == report.slug })
        }
        for target in rules?.targets ?? [] where target.detected && !rows.contains(where: { $0.slug == target.harness }) {
            rows.append(AgentRowInfo(slug: target.harness, name: target.displayName, connected: false, target: target))
        }
        return rows.sorted { (order.firstIndex(of: $0.slug) ?? 99) < (order.firstIndex(of: $1.slug) ?? 99) }
    }

    var unconnected: [AgentRowInfo] { rows.filter { !$0.connected } }
    var hasClaudeCode: Bool { rows.contains { $0.slug == "claude-code" } }

    var primaryTitle: String {
        if applied { return "Continue" }
        if busy { return "Connecting…" }
        let n = unconnected.count
        if n > 0 { return rulesOn ? "Connect \(n) more and add rules" : "Connect \(n) more" }
        return rulesOn || (hookOn && hasClaudeCode) ? "Add rules" : "Continue"
    }

    func load() async {
        guard live else { return }
        if client.scan == nil { await client.fetchScan() }
        async let rules = try? client.fetchRulesStatus()
        async let harnesses = try? client.fetchHarnessStatus(recheck: false)
        if let fetched = await rules { self.rules = fetched }
        if let fetched = await harnesses { self.harnesses = fetched }
    }

    func connect(_ row: AgentRowInfo) async -> Bool {
        guard !DevSpace.isOn, live else { return true }
        connecting.insert(row.slug)
        defer { connecting.remove(row.slug) }
        do {
            try await client.registerMcp(harness: row.slug)
            rowErrors[row.slug] = nil
            return true
        } catch {
            rowErrors[row.slug] = "Couldn't connect. \(error.localizedDescription)"
            return false
        }
    }

    /// Connects every app that isn't yet, then writes the rules and the hook. Never writes in DevSpace.
    func apply() async {
        guard !busy else { return }
        error = nil
        guard live, !DevSpace.isOn else {
            applied = true
            return
        }
        busy = true
        defer { busy = false }
        var ok = true
        for row in unconnected {
            if await !connect(row) { ok = false }
        }
        if rulesOn {
            let slugs = rows.filter { $0.connected && $0.writable }.map(\.slug)
            do {
                if !slugs.isEmpty { rules = try await client.installRules(harnesses: slugs) }
            } catch {
                self.error = "Couldn't add the rules. \(error.localizedDescription)"
                ok = false
            }
        }
        if hookOn, hasClaudeCode {
            do {
                let hook = try await client.installSessionHook()
                if let failure = hook.error {
                    self.error = "Couldn't add the Claude Code hook. \(failure)"
                    ok = false
                }
            } catch {
                self.error = "Couldn't add the Claude Code hook. \(error.localizedDescription)"
                ok = false
            }
        }
        applied = ok
    }

    func detail(for row: AgentRowInfo) -> (text: String, ok: Bool) {
        if let failure = rowErrors[row.slug] ?? row.target?.error { return (failure, false) }
        guard row.connected else { return ("On this Mac, not connected", false) }
        if let file = row.target?.file, row.target?.installed == true {
            return ("Connected · rules added to \(Format.displayPath(file))", true)
        }
        if let paste = row.pasteInto, applied, rulesOn {
            return ("Connected · copy the lines into \(paste)", true)
        }
        return ("Connected · doesn't know when to use That Thing yet", false)
    }
}

struct AgentsStep: View {
    @ObservedObject var model: AgentsStepModel
    @ObservedObject var client: DaemonClient
    let next: () -> Void
    @State private var sawT3Code = false

    private var showT3Code: Bool {
        sawT3Code || T3CodeApp.isInstalledOnMac || model.harnesses.first(where: { $0.id == "t3-code" })?.installed == true
    }

    var body: some View {
        StepFrame(
            step: 2, title: "Connect your agents",
            message: "Connected agents can search your saves. Telling them when to look is what makes them use it without being asked."
        ) {
            ScrollViewReader { proxy in content(proxy) }
        } action: {
            HStack(spacing: 16) {
                if !model.applied { QuietLink("Skip", action: next) }
                Button(model.primaryTitle) {
                    if model.applied {
                        next()
                    } else {
                        Task { await model.apply() }
                    }
                }
                .buttonStyle(.primary)
                .disabled(model.busy)
                .keyboardShortcut(.defaultAction)
            }
        }
        .task {
            await model.load()
            if model.harnesses.first(where: { $0.id == "t3-code" })?.installed == true { sawT3Code = true }
        }
        .onChange(of: model.harnesses.first(where: { $0.id == "t3-code" })?.installed) { _, installed in
            if installed == true { sawT3Code = true }
        }
    }

    private func content(_ proxy: ScrollViewProxy) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(spacing: 0) {
                ForEach(model.rows) { row in agentRow(row) }
                if showT3Code {
                    T3CodeSetupRow(client: client, harnesses: $model.harnesses)
                }
                if model.rows.isEmpty && !showT3Code {
                    Text(
                        client.scan == nil && model.scanOverride == nil
                            ? "Looking for agents…" : "No agents found. You can connect one later in Settings."
                    )
                    .textStyle(.body, Palette.text2)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.vertical, 14)
                    .hairline(.top)
                }
            }
            .hairline(.bottom)
            VStack(spacing: 0) {
                SwitchRow(
                    title: "Tell them when to use That Thing",
                    detail: "Adds \(model.rules?.ruleLineCount ?? 6) lines to each app's rules. Remove them any time in Settings.",
                    isOn: $model.rulesOn,
                    link: (model.showLines ? "Hide the lines" : "See the lines", { toggleLines(proxy) })
                )
                if model.showLines {
                    MonoCard(text: model.rules?.text ?? "Loading the lines…")
                        .padding(.top, 4)
                        .padding(.bottom, 12)
                        .id("lines")
                }
                if model.hasClaudeCode {
                    SwitchRow(
                        title: "Load my profile when Claude Code starts",
                        detail: "A session-start hook, so it works even if the agent skips its rules.",
                        isOn: $model.hookOn)
                }
            }
            .hairline(.bottom)
            .padding(.top, 18)
            if let error = model.error {
                InlineError(error).padding(.top, 10)
            }
        }
        .frame(maxWidth: 580, alignment: .leading)
    }

    private func toggleLines(_ proxy: ScrollViewProxy) {
        withAnimation(Motion.reduceMotion ? nil : Motion.shift) { model.showLines.toggle() }
        guard model.showLines else { return }
        DispatchQueue.main.async {
            withAnimation(Motion.reduceMotion ? nil : Motion.reveal) { proxy.scrollTo("lines", anchor: .center) }
        }
    }

    @ViewBuilder
    private func agentRow(_ row: AgentRowInfo) -> some View {
        let detail = model.detail(for: row)
        SettingRow(title: row.name, detail: detail.text, detailColor: detail.ok ? Palette.ok : Palette.text2) {
            HStack(spacing: 8) {
                if !row.connected {
                    if model.connecting.contains(row.slug) {
                        ProgressView().controlSize(.small)
                    } else {
                        Button("Connect") { Task { _ = await model.connect(row) } }
                            .buttonStyle(.outlineSmall)
                            .disabled(model.busy)
                    }
                } else {
                    if let text = model.rules?.text, row.pasteInto != nil, model.applied, model.rulesOn {
                        Button(model.copied == row.slug ? "Copied" : "Copy") {
                            Clipboard.copy(text)
                            model.copied = row.slug
                        }
                        .buttonStyle(.outlineSmall)
                    }
                    Chip(text: model.applied ? "Ready" : "Connected", color: model.applied ? Palette.ok : Palette.text2)
                }
            }
        }
    }
}
