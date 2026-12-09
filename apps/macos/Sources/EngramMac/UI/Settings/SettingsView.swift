import AppKit
import ServiceManagement
import SwiftUI

enum SettingsPane: String, CaseIterable, Identifiable {
    case general, capture, agents, profile, sync, vault, updates, about
    var id: String { rawValue }

    var title: String {
        switch self {
        case .general: "General"
        case .capture: "Capture"
        case .agents: "Agents"
        case .profile: "Profile"
        case .sync: "Sync and devices"
        case .vault: "Vault"
        case .updates: "Updates"
        case .about: "About"
        }
    }

    var subtitle: String? {
        switch self {
        case .general: nil
        case .capture: "One shortcut, from anywhere on your Mac."
        case .agents: "Tools that can read and add to your brain."
        case .profile: "Synced context in ~/Engram/profile.md. Never edits global harness files."
        case .sync: "Every file is encrypted on this Mac before it leaves."
        case .vault: "Plain Markdown files. Yours to open, move, or back up."
        case .updates: nil
        case .about: nil
        }
    }
}

struct SettingsView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient

    var body: some View {
        HStack(spacing: 0) {
            SettingsSidebar(selection: $app.settingsPane)
                .frame(width: 196)
                .frame(maxHeight: .infinity)
                .background(Palette.sidebar)
                .hairline(.trailing)
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    PaneHeader(pane: app.settingsPane)
                    pane
                }
                .padding(.horizontal, 32)
                .padding(.top, 34)
                .padding(.bottom, 28)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollIndicators(.never)
            .id(app.settingsPane)
        }
        .background(Palette.ground)
        .task {
            await client.refreshAll()
            await app.syncHandoffTargetFromDaemon()
        }
    }

    @ViewBuilder private var pane: some View {
        switch app.settingsPane {
        case .general: GeneralPane(app: app)
        case .capture: CapturePane(app: app)
        case .agents: AgentsPane(app: app, client: client)
        case .profile: ProfilePane(client: client)
        case .sync: SyncPane(app: app, client: client)
        case .vault: VaultPane(client: client)
        case .updates: UpdatesPane(app: app)
        case .about: AboutPane(client: client)
        }
    }
}

// MARK: - Frame

private struct SettingsSidebar: View {
    @Binding var selection: SettingsPane

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(SettingsPane.allCases) { pane in
                let on = pane == selection
                Button {
                    selection = pane
                } label: {
                    Text(pane.title)
                        .textStyle(.bodyMedium, on ? Palette.text : Palette.text2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 10)
                        .frame(height: 30)
                        .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(on ? Palette.raised.opacity(0.55) : .clear))
                        .contentShape(Rectangle())
                }
                .buttonStyle(PlainPressStyle())
            }
            Spacer()
        }
        .padding(.horizontal, 10)
        .padding(.top, 52)
    }
}

private struct PaneHeader: View {
    let pane: SettingsPane
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(pane.title).textStyle(.title)
            if let subtitle = pane.subtitle {
                Text(subtitle).textStyle(.body, Palette.text2)
            }
        }
        .padding(.bottom, 18)
    }
}

/// A settings row: label and optional detail on the left, a control on the right, hairline on top.
struct SettingRow<Trailing: View>: View {
    let title: String
    var detail: String? = nil
    var detailColor: Color = Palette.text2
    @ViewBuilder var trailing: () -> Trailing

    var body: some View {
        HStack(alignment: .center, spacing: 16) {
            VStack(alignment: .leading, spacing: 3) {
                Text(title).textStyle(.bodyLarge)
                if let detail {
                    Text(detail).textStyle(.secondary, detailColor).fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: 12)
            trailing()
        }
        .padding(.vertical, 12)
        .frame(minHeight: 50)
        .hairline(.top)
    }
}

extension SettingRow where Trailing == EmptyView {
    init(title: String, detail: String? = nil) {
        self.init(title: title, detail: detail) { EmptyView() }
    }
}

/// Plain value on the right of a row.
private struct RowValue: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View { Text(text).textStyle(.body, Palette.text2).lineLimit(1).truncationMode(.middle) }
}

/// Marks a control that the backend doesn't support yet.
private struct NotWiredNote: View {
    let text: String
    var body: some View {
        HStack(spacing: 6) {
            Dot(color: Palette.text3, size: 5)
            Text(text).textStyle(.small, Palette.text3)
        }
        .padding(.top, 10)
    }
}

// MARK: - General

private struct GeneralPane: View {
    @ObservedObject var app: AppModel
    @State private var openAtLogin = LoginItem.isOn
    @State private var loginError: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 10) {
                Text("Appearance").textStyle(.bodyLarge)
                HStack(spacing: 10) {
                    ForEach(ThemePreference.allCases) { theme in
                        ThemeSwatch(theme: theme, selected: app.theme == theme) { app.theme = theme }
                    }
                }
            }
            .padding(.bottom, 18)

            SettingRow(title: "Capture shortcut", detail: "Change it in Capture") {
                Button {
                    app.settingsPane = .capture
                } label: {
                    Kbd(app.captureShortcut.display)
                }
                .buttonStyle(PlainPressStyle())
            }
            SettingRow(title: "Open at login", detail: loginError, detailColor: Palette.text3) {
                Toggle("", isOn: $openAtLogin).toggleStyle(QuietToggleStyle())
            }
            SettingRow(
                title: "Hand off to",
                detail: app.handoffError ?? "The agent Ask and capture pick first",
                detailColor: app.handoffError != nil ? Palette.accent : Palette.text2
            ) {
                Menu {
                    Button("Automatic") { app.defaultAgentID = nil }
                    Divider()
                    ForEach(HandoffTarget.allCases, id: \.self) { target in
                        Button(target.name) { app.defaultAgentID = target.rawValue }
                    }
                } label: {
                    HStack(spacing: 6) {
                        Text(app.defaultAgentDisplayName)
                        IconView(.chev, size: 10).foregroundStyle(Palette.text3)
                    }
                    .textStyle(.body)
                    .padding(.horizontal, 10)
                    .frame(height: 26)
                    .ringed(radius: Radius.control)
                }
                .menuStyle(.button)
                .buttonStyle(.plain)
                .fixedSize()
            }
        }
        .onChange(of: openAtLogin) { _, on in
            loginError = LoginItem.set(on)
            if loginError != nil { openAtLogin = LoginItem.isOn }
        }
    }
}

private struct ThemeSwatch: View {
    let theme: ThemePreference
    let selected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(spacing: 7) {
                ZStack {
                    switch theme {
                    case .light: Color(hex: 0xF5F5F7)
                    case .dark: Color(hex: 0x1E1E1E)
                    case .system:
                        HStack(spacing: 0) {
                            Color(hex: 0xF5F5F7)
                            Color(hex: 0x1E1E1E)
                        }
                    }
                    miniWindow
                }
                .frame(width: 112, height: 64)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(selected ? Palette.accent : Palette.line2, lineWidth: selected ? 2 : 1)
                }
                Text(theme == .system ? "System" : theme.title)
                    .textStyle(.secondary, selected ? Palette.text : Palette.text2)
            }
        }
        .buttonStyle(PlainPressStyle())
        .accessibilityLabel(Text("\(theme.title) appearance"))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    /// A tiny pill bar so the swatch reads as the app, not a colour chip.
    private var miniWindow: some View {
        VStack(spacing: 5) {
            Capsule().fill(Color.gray.opacity(0.35)).frame(width: 34, height: 6)
            RoundedRectangle(cornerRadius: 3).fill(Color.gray.opacity(0.22)).frame(width: 58, height: 12)
        }
    }
}

extension Color {
    fileprivate init(hex: UInt32) {
        self.init(red: Double((hex >> 16) & 0xFF) / 255, green: Double((hex >> 8) & 0xFF) / 255, blue: Double(hex & 0xFF) / 255)
    }
}

/// Open at login through SMAppService. Only a bundled, signed Engram.app can register; the dev build can't.
enum LoginItem {
    static var isOn: Bool { SMAppService.mainApp.status == .enabled }

    /// Returns an error message, or nil on success.
    static func set(_ on: Bool) -> String? {
        if DevSpace.isOn { return "Not changed in test runs" }
        guard Bundle.main.bundleURL.pathExtension == "app" else { return "Works in the installed app, not the dev build" }
        do {
            if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
            return nil
        } catch {
            return error.localizedDescription
        }
    }
}

// MARK: - Capture

private struct CapturePane: View {
    @ObservedObject var app: AppModel
    @AppStorage(CaptureSettings.attachContextKey) private var attachContext = true

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(
                title: "Capture shortcut",
                detail: app.captureShortcutConflict
                    ? "Another app has \(HotkeyShortcut.savedCapture.display), so \(app.captureShortcut.display) is in use"
                    : "Click to record another",
                detailColor: app.captureShortcutConflict ? Palette.accent : Palette.text2
            ) {
                ShortcutRecorder(app: app)
            }
            SettingRow(title: "Ask from anywhere", detail: "Opens Engram on Ask") {
                Kbd(HotkeyShortcut.recall.display)
            }
            SettingRow(
                title: "Attach what you're looking at",
                detail: "The page or selection in the app you were in. Remove it before saving if you don't want it."
            ) {
                Toggle("", isOn: $attachContext).toggleStyle(QuietToggleStyle())
            }
            SettingRow(title: "Save and ask", detail: "Saves, then offers to hand the thought to an agent") {
                Kbd("⌘ ↵")
            }
            SettingRow(title: "Screenshot into capture", detail: "Pick a region while the capture panel is open") {
                Kbd("⌘ ⇧ S")
            }
        }
    }
}

enum CaptureSettings {
    static let attachContextKey = "captureAttachContext"
    static var attachContext: Bool {
        UserDefaults.standard.object(forKey: attachContextKey) as? Bool ?? true
    }
}

/// Click, then press the new combination. Esc cancels.
struct ShortcutRecorder: View {
    @ObservedObject var app: AppModel
    @State private var recording = false
    @State private var monitor: Any?
    @State private var hint: String?

    var body: some View {
        VStack(alignment: .trailing, spacing: 4) {
            Button {
                recording ? stop() : start()
            } label: {
                Text(recording ? "Type a shortcut" : app.captureShortcut.display)
                    .font(Typeface.geist(12.5, weight: 500))
                    .foregroundStyle(recording ? Palette.accent : Palette.text)
                    .padding(.horizontal, 10)
                    .frame(minWidth: 84, minHeight: 28)
                    .ringed(Palette.raised.opacity(0.5), radius: 8, ring: recording ? Palette.accent : Palette.line2)
            }
            .buttonStyle(PlainPressStyle())
            if let hint {
                Text(hint).textStyle(.small, Palette.text3)
            }
        }
        .onDisappear { stop() }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.willCloseNotification)) { _ in
            if recording { stop() }
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didResignActiveNotification)) { _ in
            if recording { stop() }
        }
    }

    private func start() {
        recording = true
        hint = "Use ⌘, ⌥ or ⌃ with a key"
        app.pauseShortcuts(true)
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            if event.keyCode == 53 {
                stop()
                return nil
            }
            guard let shortcut = HotkeyShortcut(event: event) else {
                hint = "Add ⌘, ⌥ or ⌃"
                return nil
            }
            app.changeCaptureShortcut(shortcut)
            stop(resume: false)
            return nil
        }
    }

    private func stop(resume: Bool = true) {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        if recording && resume { app.pauseShortcuts(false) }
        recording = false
        hint = nil
    }
}

// MARK: - Agents

private struct AgentsPane: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @State private var harnesses: [HarnessStatus] = []
    @State private var readsBySlug: [String: Int] = [:]
    @State private var unattributedReads = 0
    @State private var busy: String?
    @State private var rechecking = false
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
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
            SettingRow(title: "Another tool", detail: "Copy the MCP config into any client") {
                Button(copied ? "Copied" : "Copy config") {
                    Clipboard.copy(AgentsPane.mcpConfig(client))
                    copied = true
                    Task {
                        try? await Task.sleep(for: .seconds(1.6))
                        copied = false
                    }
                }
                .buttonStyle(.outlineSmall)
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
        /// T3 Code takes hand-offs but has no MCP entry to turn on or off.
        var usesMcp = true
        let detail: String
    }

    /// Agents found by the scan, in catalog order, plus T3 Code from the harness check.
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

    /// Per-agent read totals from `capture_agent_reads`. Any remaining reads (such as reads from
    /// unnamed MCP clients) stay in `unattributedReads` instead of being dropped or reassigned.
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

    /// Removes only Engram's entry from the agent's MCP config. Its other servers stay.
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

    /// Probes sign-in again, so a fresh `claude auth login` or `codex login` shows at once.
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

    static func mcpConfig(_ client: DaemonClient) -> String {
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

/// Shared T3 Code connection row used in Settings → Agents and Onboarding Step 4.
/// Detects `/Applications/T3 Code*.app` and lets the user paste or clear `t3_code_mcp_url`.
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

/// The scan and the harness check name agents differently.
enum HarnessID {
    static func status(forScan slug: String) -> String {
        slug == "claude-code" ? "claude" : slug
    }
}

// MARK: - Profile

private struct ProfilePane: View {
    @ObservedObject var client: DaemonClient
    @State private var profile: ProfileResponse?
    @State private var baseContent = ""
    @State private var baseUpdatedAt: String?
    @State private var draft = ""
    @State private var changedExternally = false
    @State private var saving = false
    @State private var showInterviewPreview = false
    @State private var showSnippetPreview = false
    @State private var feedback: (text: String, ok: Bool)?

    private var isDirty: Bool {
        draft != baseContent
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(
                title: "Teach Engram about me",
                detail: "Paste this interview prompt into any connected agent to build your profile with confirmation."
            ) {
                HStack(spacing: 8) {
                    Button(showInterviewPreview ? "Hide" : "Preview") {
                        showInterviewPreview.toggle()
                    }
                    .buttonStyle(.outlineSmall)
                    Button("Copy prompt") {
                        if let prompt = profile?.interviewPrompt, !prompt.isEmpty {
                            Clipboard.copy(prompt)
                            feedback = ("Copied interview prompt (\(profile?.interviewPromptVersion ?? "v1"))", true)
                        }
                    }
                    .buttonStyle(.primarySmall)
                    .disabled(profile?.interviewPrompt.isEmpty ?? true)
                }
            }

            if showInterviewPreview, let prompt = profile?.interviewPrompt {
                Text(prompt)
                    .textStyle(.secondary, Palette.text2)
                    .textSelection(.enabled)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .ringed(Palette.panel, radius: 10, ring: Palette.line2)
                    .padding(.bottom, 14)
            }

            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("profile.md")
                        .textStyle(.bodyMedium)
                    Spacer()
                    if let profile {
                        Text(profile.exists ? "\(profile.wordCount) words · \(profile.charCount) chars" : "Not created yet")
                            .textStyle(.secondary, Palette.text3)
                    }
                }
                if changedExternally {
                    HStack(spacing: 8) {
                        Text("profile.md changed elsewhere while you were editing.")
                            .textStyle(.secondary, Palette.accent)
                        Spacer()
                        Button("Reload latest") {
                            if let profile {
                                baseContent = profile.content
                                baseUpdatedAt = profile.updatedAt
                                draft = profile.content
                                changedExternally = false
                                feedback = ("Reloaded latest profile.md", true)
                            }
                        }
                        .buttonStyle(.outlineSmall)
                        Button("Overwrite") { save(force: true) }
                            .buttonStyle(.outlineSmall)
                            .disabled(saving)
                    }
                    .padding(10)
                    .ringed(Palette.panel, radius: 8, ring: Palette.accent.opacity(0.5))
                }
                TextEditor(text: $draft)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(Palette.text)
                    .scrollContentBackground(.hidden)
                    .padding(10)
                    .frame(minHeight: 200, maxHeight: 280)
                    .ringed(Palette.panel, radius: 10, ring: Palette.line2)

                HStack(spacing: 8) {
                    Button(saving ? "Saving…" : "Save") { save(force: false) }
                        .buttonStyle(.primarySmall)
                        .disabled(saving || !isDirty || changedExternally)
                    if draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                        let template = profile?.template, !template.isEmpty
                    {
                        Button("Use template") { draft = template }
                            .buttonStyle(.outlineSmall)
                    }
                    if isDirty {
                        Button("Revert") {
                            draft = profile?.content ?? baseContent
                            baseContent = profile?.content ?? baseContent
                            baseUpdatedAt = profile?.updatedAt
                            changedExternally = false
                        }
                        .buttonStyle(.outlineSmall)
                        .disabled(saving)
                    }
                    Spacer()
                    if let path = profile?.path, !path.isEmpty, profile?.exists == true {
                        Button("Reveal") {
                            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
                        }
                        .buttonStyle(.outlineSmall)
                    }
                }
                if let feedback {
                    Text(feedback.text)
                        .textStyle(.secondary, feedback.ok ? Palette.text2 : Palette.accent)
                }
            }
            .padding(.vertical, 14)
            .hairline(.top)

            SettingRow(
                title: "Optional harness snippet",
                detail: "Engram never edits ~/.claude/CLAUDE.md or ~/.codex/AGENTS.md. Preview and copy only if you want it."
            ) {
                HStack(spacing: 8) {
                    Button(showSnippetPreview ? "Hide" : "Preview") {
                        showSnippetPreview.toggle()
                    }
                    .buttonStyle(.outlineSmall)
                    Button("Copy snippet") {
                        if let snippet = profile?.harnessSnippet, !snippet.isEmpty {
                            Clipboard.copy(snippet)
                            feedback = ("Copied optional harness snippet", true)
                        }
                    }
                    .buttonStyle(.outlineSmall)
                    .disabled(profile?.harnessSnippet.isEmpty ?? true)
                }
            }

            if showSnippetPreview, let snippet = profile?.harnessSnippet {
                Text(snippet)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(Palette.text2)
                    .textSelection(.enabled)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .ringed(Palette.panel, radius: 10, ring: Palette.line2)
                    .padding(.bottom, 14)
            }
        }
        .task { await load(initial: true) }
        .onChange(of: client.revision) { _, _ in
            Task { await load(initial: false) }
        }
    }

    private func load(initial: Bool) async {
        do {
            let fetched = try await client.fetchProfile()
            profile = fetched
            if let loadError = fetched.loadError, !loadError.isEmpty {
                feedback = ("Couldn't read profile.md: \(loadError)", false)
            }
            if initial || !isDirty {
                baseContent = fetched.content
                baseUpdatedAt = fetched.updatedAt
                draft = fetched.content
                changedExternally = false
            } else if fetched.content != baseContent || fetched.updatedAt != baseUpdatedAt {
                changedExternally = true
            }
        } catch {
            feedback = ("Couldn't load profile. \(error.localizedDescription)", false)
        }
    }

    private func save(force: Bool) {
        guard !saving else { return }
        saving = true
        feedback = nil
        let toSave = draft
        let expected = baseUpdatedAt
        Task {
            defer { saving = false }
            do {
                let updated = try await client.saveProfile(
                    content: toSave,
                    expectedUpdatedAt: expected,
                    checkExpected: !force && profile?.loadError == nil
                )
                profile = updated
                baseContent = updated.content
                baseUpdatedAt = updated.updatedAt
                draft = updated.content
                changedExternally = false
                feedback = (updated.exists ? "Saved profile.md" : "Cleared profile.md", true)
            } catch let err as DaemonError where err.status == 409 {
                if let latest = try? await client.fetchProfile() {
                    profile = latest
                }
                changedExternally = true
                feedback = (err.localizedDescription, false)
            } catch {
                feedback = ("Couldn't save profile. \(error.localizedDescription)", false)
            }
        }
    }
}

// MARK: - Sync

private struct SyncPane: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @State private var syncing = false
    @State private var settingUp = false
    @State private var needsUnlock = false
    @State private var unlockPassphrase = ""
    @State private var server = ""
    @State private var passphrase = ""
    @State private var error: String?
    @State private var tokenInKeychain = false

    private var sync: SyncStatusSummary { client.status?.sync ?? .localOnly }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "This Mac", detail: client.status?.deviceName) {
                RowValue(thisMacState)
            }
            if sync.enabled {
                SettingRow(title: "Relay") { RowValue(sync.serverURL ?? "") }
                SettingRow(title: "Encryption") { RowValue(tokenInKeychain ? "End-to-end · Keychain" : "End-to-end") }
                if !sync.conflicts.isEmpty {
                    SettingRow(title: "Conflicts", detail: "Both copies are kept in the vault") {
                        RowValue("\(sync.conflicts.count)")
                    }
                }
                if needsUnlock {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Enter your vault passphrase to unlock sync for this session")
                            .textStyle(.secondary, Palette.text2)
                        HStack(spacing: 8) {
                            SecureField("Passphrase", text: $unlockPassphrase)
                                .textFieldStyle(.plain)
                                .textStyle(.body)
                                .padding(.horizontal, 10).frame(height: 30)
                                .ringed(Palette.panel, radius: 8, ring: Palette.line2)
                                .onSubmit {
                                    if !unlockPassphrase.isEmpty && !syncing { syncNow(passphrase: unlockPassphrase) }
                                }
                            Button(syncing ? "Unlocking…" : "Unlock & sync") { syncNow(passphrase: unlockPassphrase) }
                                .buttonStyle(.primary)
                                .disabled(unlockPassphrase.isEmpty || syncing)
                            Button("Cancel") {
                                needsUnlock = false
                                unlockPassphrase = ""
                                error = nil
                            }
                            .buttonStyle(.outline)
                        }
                    }
                    .padding(.top, 14)
                    .hairline(.top)
                } else {
                    HStack(spacing: 8) {
                        Button(syncing ? "Syncing…" : "Sync now") { syncNow(passphrase: nil) }
                            .buttonStyle(.outline).disabled(syncing)
                    }
                    .padding(.top, 14)
                    .hairline(.top)
                }
            } else if settingUp {
                setupForm
            } else {
                SettingRow(title: "Sync", detail: "Off. Everything stays on this Mac.") {
                    Button("Set up") { settingUp = true }.buttonStyle(.outlineSmall)
                }
            }
            if let error {
                Text(error).textStyle(.secondary, Palette.accent).padding(.top, 10)
            }
        }
        .task(id: sync.enabled) {
            tokenInKeychain = (try? await client.fetchSettings())?.sync.tokenInKeychain ?? false
        }
    }

    private var thisMacState: String {
        guard sync.enabled else { return "On this Mac only" }
        if sync.pendingChanges > 0 { return "\(sync.pendingChanges) changes waiting" }
        if let at = sync.lastSyncAt, let date = Format.date(at) {
            return "Synced \(When.short(date))"
        }
        return "Up to date"
    }

    private var setupForm: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Relay address").textStyle(.secondary, Palette.text2)
            TextField("https://", text: $server)
                .textFieldStyle(.plain)
                .textStyle(.body)
                .padding(.horizontal, 10).frame(height: 30)
                .ringed(Palette.panel, radius: 8, ring: Palette.line2)
            Text("Passphrase").textStyle(.secondary, Palette.text2)
            SecureField("Used to make the key on this Mac. It's never sent.", text: $passphrase)
                .textFieldStyle(.plain)
                .textStyle(.body)
                .padding(.horizontal, 10).frame(height: 30)
                .ringed(Palette.panel, radius: 8, ring: Palette.line2)
            HStack {
                Button("Cancel") { settingUp = false }.buttonStyle(.outline)
                Button("Turn on sync") { register() }
                    .buttonStyle(.primary)
                    .disabled(server.isEmpty || passphrase.count < 8)
            }
            .padding(.top, 4)
        }
        .padding(.top, 14)
        .hairline(.top)
    }

    private func register() {
        error = nil
        Task {
            do {
                let result = try await client.registerSync(serverURL: server, passphrase: passphrase, vaultID: sync.vaultID)
                passphrase = ""
                settingUp = false
                app.show(result.warning ?? "Sync is on", dot: Palette.ok)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func syncNow(passphrase: String?) {
        syncing = true
        error = nil
        Task {
            defer { syncing = false }
            do {
                let report = try await client.triggerSync(passphrase: passphrase)
                unlockPassphrase = ""
                needsUnlock = false
                app.show("Synced. \(report.pulled) in, \(report.pushed) out", dot: Palette.ok)
            } catch let err as DaemonError where err.status == 401 {
                needsUnlock = true
                self.error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

// MARK: - Vault

private struct VaultPane: View {
    @ObservedObject var client: DaemonClient

    var body: some View {
        let status = client.status
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: Format.displayPath(status?.vaultDir ?? ""), detail: "\(status?.captureCount ?? 0) saves") {
                Button("Show in Finder") {
                    guard let dir = status?.vaultDir, !dir.isEmpty else { return }
                    NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: dir)])
                }
                .buttonStyle(.outlineSmall)
            }
            SettingRow(title: "Search index", detail: status?.embeddingModel.map { "On this Mac · \($0)" }) {
                RowValue("\(status?.embeddedCount ?? 0) of \(status?.captureCount ?? 0)")
            }
            FilingSettings(client: client)
            VideoTranscriptionSettingsView(client: client)
            SettingRow(title: "Areas") {
                RowValue("\(status?.spaceCounts.count ?? 0)")
            }
        }
    }
}

/// The engine that files each save. Custom asks for an endpoint and the name of the
/// environment variable holding its key; the key itself never passes through the app.
private struct FilingSettings: View {
    @ObservedObject var client: DaemonClient
    @State private var settings: SettingsResponse?
    @State private var editingCustom = false
    @State private var endpoint = ""
    @State private var keyEnv = ""
    @State private var saving = false
    @State private var error: String?

    private static let providers = ["auto", "local", "gemini-decisions", "jev", "custom"]

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "Filing", detail: detail) {
                if saving {
                    ProgressView().controlSize(.small)
                } else {
                    providerMenu
                }
            }
            if editingCustom { customForm }
            if let error {
                Text(error).textStyle(.secondary, Palette.accent).padding(.bottom, 10)
            }
        }
        .task { await load() }
    }

    private var configured: String { settings?.decisions.provider ?? client.status?.decisionsProvider ?? "auto" }

    private var detail: String {
        let active = settings?.activeDecisionsProvider ?? client.status?.decisionsProvider
        if configured == "auto", let active { return "Picks an area for each save · using \(Self.name(active))" }
        return "Picks an area for each save"
    }

    private var providerMenu: some View {
        Menu {
            ForEach(Self.providers, id: \.self) { provider in
                Button(Self.name(provider)) { choose(provider) }
            }
        } label: {
            HStack(spacing: 6) {
                Text(Self.name(editingCustom ? "custom" : configured))
                IconView(.chev, size: 10).foregroundStyle(Palette.text3)
            }
            .textStyle(.body)
            .padding(.horizontal, 10)
            .frame(height: 26)
            .ringed(radius: Radius.control)
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .fixedSize()
    }

    private var customForm: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Endpoint").textStyle(.secondary, Palette.text2)
            TextField("https://", text: $endpoint)
                .textFieldStyle(.plain)
                .textStyle(.body)
                .padding(.horizontal, 10).frame(height: 30)
                .ringed(Palette.panel, radius: 8, ring: Palette.line2)
            Text("Key variable").textStyle(.secondary, Palette.text2)
            TextField("The name of the environment variable, like MY_API_KEY", text: $keyEnv)
                .textFieldStyle(.plain)
                .textStyle(.body)
                .padding(.horizontal, 10).frame(height: 30)
                .ringed(Palette.panel, radius: 8, ring: Palette.line2)
            HStack {
                Button("Cancel") {
                    editingCustom = false
                    error = nil
                }.buttonStyle(.outline)
                Button("Use this endpoint") { saveCustom() }
                    .buttonStyle(.primary)
                    .disabled(endpoint.trimmingCharacters(in: .whitespaces).isEmpty || saving)
            }
            .padding(.top, 4)
        }
        .padding(.bottom, 14)
    }

    static func name(_ provider: String) -> String {
        switch provider {
        case "auto": "Automatic"
        case "local": "On this Mac"
        case "gemini-decisions", "gemini": "Gemini Decisions"
        case "jev": "Jev"
        case "custom": "Custom"
        default: Format.titleCase(slug: provider)
        }
    }

    private func load() async {
        guard let fresh = try? await client.fetchSettings() else { return }
        settings = fresh
        endpoint = fresh.decisions.endpoint ?? ""
        keyEnv = fresh.decisions.apiKeyEnv ?? ""
    }

    private func choose(_ provider: String) {
        error = nil
        if provider == "custom" {
            editingCustom = true
            return
        }
        editingCustom = false
        guard provider != configured else { return }
        save(DecisionsPatch(provider: provider))
    }

    /// Sends the endpoint only when it was edited: the daemon shows it without credentials, so
    /// echoing it back unchanged could drop them.
    private func saveCustom() {
        let typed = endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
        let env = keyEnv.trimmingCharacters(in: .whitespacesAndNewlines)
        var patch = DecisionsPatch(provider: "custom", apiKeyEnv: env)
        if typed != (settings?.decisions.endpoint ?? "") { patch.endpoint = typed }
        save(patch) { editingCustom = false }
    }

    private func save(_ patch: DecisionsPatch, then done: @escaping () -> Void = {}) {
        saving = true
        Task {
            defer { saving = false }
            do {
                settings = try await client.patchDecisions(patch)
                error = nil
                done()
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

/// Opt-in on-device video speech-to-text. Reuses an already-downloaded model on disk immediately,
/// or explicitly asks the user before downloading Cohere Transcribe 2 (~2.4 GB).
struct VideoTranscriptionSettingsView: View {
    @ObservedObject var client: DaemonClient
    @State private var settings: SettingsResponse?
    @State private var confirmingDownload: Bool
    @State private var saving = false
    @State private var error: String?

    private static let providers = ["auto", "cohere-mlx", "whisper-cli"]

    init(
        client: DaemonClient,
        initialSettings: SettingsResponse? = nil,
        initialConfirmingDownload: Bool = false
    ) {
        self.client = client
        _settings = State(initialValue: initialSettings)
        _confirmingDownload = State(initialValue: initialConfirmingDownload)
    }

    private var config: VideoTranscriptionSettings {
        settings?.videoTranscription ?? VideoTranscriptionSettings()
    }

    private var status: VideoTranscriptionStatus {
        settings?.videoTranscriptionStatus ?? VideoTranscriptionStatus()
    }

    private var isDownloading: Bool {
        status.download.status == "downloading"
    }

    private var readyEngines: [String] {
        var out: [String] = []
        for model in status.detectedModels where model.runtimeReady && !out.contains(model.engine) {
            out.append(model.engine)
        }
        return out
    }

    private var toggleBinding: Binding<Bool> {
        Binding(
            get: { config.enabled || confirmingDownload || isDownloading },
            set: { wantOn in
                handleToggle(wantOn)
            }
        )
    }

    private var detail: String {
        if isDownloading {
            return status.download.stage ?? "Downloading Cohere Transcribe 2…"
        }
        if let active = status.activeReadyModel {
            let suffix = "\(active.name) (\(active.formattedSize) in \(active.source))"
            return config.enabled
                ? "On-device · Reusing \(suffix)"
                : "On-device · Ready to reuse \(suffix)"
        }
        if status.cohereModelPresent && !status.cohereRuntimeReady {
            return "Cohere Transcribe 2 found on disk · needs MLX speech runtime to enable"
        }
        if config.enabled {
            return "Enabled · download a local speech model below to transcribe uncaptioned videos"
        }
        return "On-device speech-to-text for Reels, X clips, local videos, and noisy talks"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "Video transcription", detail: detail) {
                if saving {
                    ProgressView().controlSize(.small)
                } else {
                    Toggle("", isOn: toggleBinding)
                        .toggleStyle(QuietToggleStyle())
                        .accessibilityLabel(Text("Local video transcription"))
                }
            }

            if isDownloading {
                downloadingCard
            } else if confirmingDownload {
                confirmDownloadCard
            }

            if config.enabled && readyEngines.count > 1 {
                SettingRow(
                    title: "Speech engine",
                    detail: status.activeReadyModel.map { "Using \($0.name)" } ?? "Automatic"
                ) {
                    engineMenu
                }
            } else if config.enabled && status.appleSilicon && !status.cohereModelPresent && !isDownloading && !confirmingDownload {
                SettingRow(
                    title: "Cohere Transcribe 2",
                    detail: "Faster and cleaner on technical terms than Whisper (~\(formattedDownloadGB) GB)"
                ) {
                    Button("Download…") {
                        error = nil
                        confirmingDownload = true
                    }
                    .buttonStyle(.outlineSmall)
                }
            }

            if let errText = error ?? (status.download.status == "failed" ? status.download.error : nil) {
                Text(errText)
                    .textStyle(.secondary, Palette.accent)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.bottom, 10)
            }
        }
        .task {
            if settings == nil {
                await refresh()
            }
        }
        .task(id: isDownloading) {
            guard isDownloading else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(1200))
                await refresh()
                if status.download.status != "downloading" {
                    break
                }
            }
        }
    }

    private var formattedDownloadGB: String {
        String(format: "%.1f", status.cohereDownloadSizeGB)
    }

    private var confirmTitle: String {
        if status.cohereModelPresent && !status.cohereRuntimeReady {
            return "Install MLX speech runtime?"
        }
        return "Download Cohere Transcribe 2 (~\(formattedDownloadGB) GB)?"
    }

    private var confirmDescription: String {
        if status.cohereModelPresent && !status.cohereRuntimeReady {
            return "Cohere Transcribe 2 is already cached on this Mac. Install mlx-audio to run it locally with zero extra model downloads."
        }
        return
            "Runs locally on Apple Silicon (Apache 2.0) and is stored in the shared HuggingFace cache so other apps can reuse it. Nothing leaves this Mac."
    }

    private var missingDownloadPrereq: String? {
        if !status.appleSilicon {
            return
                "Cohere Transcribe 2 MLX requires an Apple Silicon Mac. You can still place a ggml Whisper model on disk with whisper-cli."
        }
        if !status.cohereRuntimeReady && status.missingTools.contains("uv") {
            return "Install uv first (brew install uv) so Engram can set up the MLX runtime."
        }
        return nil
    }

    private var confirmDownloadCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(confirmTitle).textStyle(.bodyMedium)
            Text(confirmDescription)
                .textStyle(.secondary, Palette.text2)
                .fixedSize(horizontal: false, vertical: true)
            if let prereq = missingDownloadPrereq {
                Text(prereq)
                    .textStyle(.secondary, Palette.accent)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 8) {
                Button(status.cohereModelPresent ? "Install runtime & enable" : "Download & enable") {
                    startDownload()
                }
                .buttonStyle(.primarySmall)
                .disabled(saving || missingDownloadPrereq != nil)

                Button("Not now") {
                    confirmingDownload = false
                    error = nil
                }
                .buttonStyle(.outlineSmall)
                .disabled(saving)
            }
            .padding(.top, 2)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .ringed(Palette.panel, radius: 10, ring: Palette.line2)
        .padding(.bottom, 12)
    }

    private var downloadingCard: some View {
        HStack(spacing: 10) {
            ProgressView().controlSize(.small)
            VStack(alignment: .leading, spacing: 2) {
                Text(status.download.stage ?? "Downloading Cohere Transcribe 2…")
                    .textStyle(.bodyMedium)
                Text("Saved in ~/.cache/huggingface/hub so other tools can reuse it.")
                    .textStyle(.small, Palette.text3)
            }
            Spacer(minLength: 8)
            Button("Cancel") { cancelDownload() }
                .buttonStyle(.outlineSmall)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .ringed(Palette.panel, radius: 10, ring: Palette.line2)
        .padding(.bottom, 12)
    }

    private var engineMenu: some View {
        Menu {
            ForEach(Self.providers, id: \.self) { provider in
                Button(Self.engineName(provider)) { chooseProvider(provider) }
            }
        } label: {
            HStack(spacing: 6) {
                Text(Self.engineName(config.provider))
                IconView(.chev, size: 10).foregroundStyle(Palette.text3)
            }
            .textStyle(.body)
            .padding(.horizontal, 10)
            .frame(height: 26)
            .ringed(radius: Radius.control)
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .fixedSize()
    }

    static func engineName(_ provider: String) -> String {
        switch provider {
        case "auto": "Automatic"
        case "cohere-mlx": "Cohere Transcribe 2"
        case "whisper-cli": "Whisper CLI"
        default: Format.titleCase(slug: provider)
        }
    }

    private func handleToggle(_ wantOn: Bool) {
        error = nil
        if !wantOn {
            confirmingDownload = false
            if isDownloading {
                cancelDownload()
            }
            if config.enabled {
                patch(VideoTranscriptionPatch(enabled: false))
            }
            return
        }
        // If a reusable model & runtime are already on disk, turn on immediately with zero download.
        if status.ready {
            confirmingDownload = false
            patch(VideoTranscriptionPatch(enabled: true))
        } else {
            // Otherwise ask the user explicitly before downloading anything.
            confirmingDownload = true
        }
    }

    private func chooseProvider(_ provider: String) {
        guard provider != config.provider else { return }
        patch(VideoTranscriptionPatch(provider: provider))
    }

    private func refresh() async {
        if let fresh = try? await client.fetchSettings() {
            settings = fresh
            if fresh.videoTranscription.enabled {
                confirmingDownload = false
            }
        }
    }

    private func patch(_ body: VideoTranscriptionPatch) {
        saving = true
        Task {
            defer { saving = false }
            do {
                settings = try await client.patchVideoTranscription(body)
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func startDownload() {
        saving = true
        error = nil
        Task {
            defer { saving = false }
            do {
                settings = try await client.downloadVideoTranscriptionModel()
                confirmingDownload = false
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func cancelDownload() {
        Task {
            do {
                settings = try await client.cancelVideoTranscriptionDownload()
                confirmingDownload = false
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

// MARK: - Updates

private struct UpdatesPane: View {
    @ObservedObject var app: AppModel
    @AppStorage("updateChannel") private var channel = "stable"
    @AppStorage("updateAutomatically") private var automatic = true

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "Version") { RowValue(AppVersion.display) }
            SettingRow(title: "Channel", detail: channel == "nightly" ? "Every night's build. Can break." : "Tested releases") {
                PillSegments(items: ["stable", "nightly"], selection: $channel, title: { $0.capitalized }, itemPadding: 12)
            }
            SettingRow(title: "Update automatically") {
                Toggle("", isOn: $automatic).toggleStyle(QuietToggleStyle())
            }
            HStack {
                Button("Check now") { app.show("No update feed in this build yet") }.buttonStyle(.outline)
                Spacer()
            }
            .padding(.top, 14)
            .hairline(.top)
            NotWiredNote(text: "Channel and checks are saved, but there's no update feed yet")
        }
    }
}

enum AppVersion {
    static var display: String {
        let info = Bundle.main.infoDictionary
        guard let short = info?["CFBundleShortVersionString"] as? String else { return "Development build" }
        let build = info?["CFBundleVersion"] as? String
        return build.map { "\(short) (\($0))" } ?? short
    }
}

// MARK: - About

private struct AboutPane: View {
    @ObservedObject var client: DaemonClient

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 14) {
                OrbitMark(size: 44, tile: true)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Engram").textStyle(.heading)
                    Text("Drop it now. Pick it up tomorrow, in any agent.").textStyle(.body, Palette.text2)
                }
            }
            .padding(.bottom, 18)
            SettingRow(title: "App") { RowValue(AppVersion.display) }
            SettingRow(title: "Engine") { RowValue(client.status.map { "engram \($0.version)" } ?? "Not running") }
            SettingRow(title: "Diagnostics", detail: "~/Library/Logs/Engram · daemon.log and app.jsonl") {
                Button("Show logs") { openLogs() }.buttonStyle(.outlineSmall)
            }
            SettingRow(title: "Typefaces", detail: "Geist and Bricolage Grotesque, SIL Open Font License") {
                Button("Licenses") { openLicenses() }.buttonStyle(.outlineSmall)
            }
        }
    }

    private func openLogs() {
        let dir = Diagnostics.logDirectory
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        NSWorkspace.shared.open(dir)
    }

    private func openLicenses() {
        if let url = Typeface.fontsDirectory { NSWorkspace.shared.activateFileViewerSelecting([url]) }
    }
}
