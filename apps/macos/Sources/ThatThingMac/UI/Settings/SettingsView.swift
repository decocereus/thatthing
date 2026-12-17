import AppKit
import ServiceManagement
import SwiftUI

enum SettingsPane: String, CaseIterable, Identifiable {
    case general, capture, permissions, agents, profile, sync, vault, updates, about
    var id: String { rawValue }

    var title: String {
        switch self {
        case .general: "General"
        case .capture: "Capture"
        case .permissions: "Permissions"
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
        case .capture: "Click a shortcut to change it. Press Delete to reset it."
        case .permissions: "macOS asks for each one the first time a feature needs it. Fix them here."
        case .agents: "Tools that can read and add to your brain."
        case .profile: "Your profile syncs with your vault. Agent configuration files stay untouched."
        case .sync: "That Thing sync encrypts your vault on this Mac. Files imports are separate."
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
        case .permissions: PermissionsPane()
        case .agents: AgentsPane(app: app, client: client)
        case .profile: ProfilePane(client: client)
        case .sync: SyncPane(app: app, client: client)
        case .vault: VaultPane(client: client)
        case .updates: UpdatesPane(updater: .shared)
        case .about: AboutPane(client: client)
        }
    }
}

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
                        .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(on ? Palette.selection : .clear))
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

struct RowValue: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View { Text(text).textStyle(.body, Palette.text2).lineLimit(1).truncationMode(.middle) }
}

struct NotWiredNote: View {
    let text: String
    var body: some View {
        HStack(spacing: 6) {
            Dot(color: Palette.text3, size: 5)
            Text(text).textStyle(.small, Palette.text3)
        }
        .padding(.top, 10)
    }
}

private struct GeneralPane: View {
    @ObservedObject var app: AppModel
    @AppStorage(DockVisibility.keepInDockKey) private var keepInDock = false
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
            SettingRow(title: "Keep in Dock after closing all windows", detail: "That Thing stays in the menu bar either way.") {
                Toggle("", isOn: $keepInDock)
                    .toggleStyle(QuietToggleStyle())
                    .accessibilityLabel("Keep in Dock after closing all windows")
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
                    case .light: Color(hex: 0xFFFFFF)
                    case .dark: Color(hex: 0x1C1D20)
                    case .system:
                        HStack(spacing: 0) {
                            Color(hex: 0xFFFFFF)
                            Color(hex: 0x1C1D20)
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

/// Open at login through SMAppService. Only a bundled, signed That Thing.app can register; the dev build can't.
enum LoginItem {
    static var isOn: Bool { SMAppService.mainApp.status == .enabled }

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

private struct CapturePane: View {
    @ObservedObject var app: AppModel
    @AppStorage(CaptureSettings.attachContextKey) private var attachContext = true

    private func shortcutDetail(_ action: ShortcutAction) -> String {
        if app.unavailable.contains(action) { return "Shortcut unavailable. Click to choose another." }
        switch action {
        case .capture:
            return app.shortcut(action) == action.saved()
                ? "Save a thought without switching apps" : "Using a fallback. Choose another shortcut."
        case .recallContext: return "See related saves and ask about a selection in place"
        case .recall: return "Open the main Ask window"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(ShortcutAction.allCases) { action in
                SettingRow(
                    title: action.title, detail: shortcutDetail(action),
                    detailColor: app.unavailable.contains(action) ? Palette.accent : Palette.text2
                ) {
                    ShortcutRecorder(app: app, action: action)
                }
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

struct ShortcutRecorder: View {
    @ObservedObject var app: AppModel
    var action: ShortcutAction = .capture
    @State private var recording = false
    @State private var monitor: Any?
    @State private var hint: String?

    var body: some View {
        VStack(alignment: .trailing, spacing: 4) {
            Button {
                recording ? stop() : start()
            } label: {
                Text(recording ? "Type a shortcut" : app.shortcut(action).display)
                    .font(Typeface.geist(12.5, weight: 500))
                    .foregroundStyle(recording ? Palette.accent : Palette.text)
                    .padding(.horizontal, 10)
                    .frame(minWidth: 84, minHeight: 28)
                    .ringed(Palette.raised.opacity(0.5), radius: 8, ring: recording ? Palette.accent : Palette.line2)
            }
            .buttonStyle(PlainPressStyle())
            .disabled(app.recording != nil && !recording)
            .accessibilityLabel("Change \(action.title) shortcut")
            .help("Press a new shortcut, Delete to reset, or Esc to cancel")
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
        guard app.recording == nil else { return }
        app.recording = action
        recording = true
        hint = "Delete to reset · Esc to cancel"
        app.pauseShortcuts(true)
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            if event.keyCode == 53 {
                stop()
                return nil
            }
            guard let shortcut = event.keyCode == 51 ? action.standard : HotkeyShortcut(event: event) else {
                hint = "Add ⌘, ⌥ or ⌃"
                return nil
            }
            if let conflict = app.conflict(for: action, shortcut: shortcut) {
                hint = "Used by \(conflict.title)"
            } else if app.changeShortcut(action, shortcut) {
                stop()
            } else {
                hint = "Shortcut unavailable. Try another."
            }
            return nil
        }
    }

    private func stop() {
        guard recording else { return }
        app.recording = nil
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        app.pauseShortcuts(false)
        recording = false
        hint = nil
    }
}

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
            SettingRow(title: "Revisited this week", detail: "Saves you or an agent opened at least a week after capture") {
                RowValue(String(status?.revisitedCount ?? 0))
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

private struct UpdatesPane: View {
    @ObservedObject var updater: AppUpdater

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "Version") { RowValue(AppVersion.display) }
            SettingRow(title: "Check for updates automatically", detail: "Once a day") {
                Toggle("", isOn: $updater.automaticallyChecks)
                    .toggleStyle(QuietToggleStyle())
                    .accessibilityLabel("Check for updates automatically")
            }
            SettingRow(title: "Download and install automatically", detail: "Updates install the next time That Thing quits.") {
                Toggle("", isOn: $updater.automaticallyDownloads)
                    .toggleStyle(QuietToggleStyle())
                    .accessibilityLabel("Download and install automatically")
            }
            .disabled(!updater.automaticallyChecks)
            HStack(spacing: 12) {
                Button("Check now") { updater.checkForUpdates(nil) }
                    .buttonStyle(.outline)
                    .disabled(!updater.canCheckForUpdates)
                if let last = updater.lastCheck {
                    Text("Last checked \(last.formatted(.relative(presentation: .named)))").textStyle(.small, Palette.text3)
                }
                Spacer()
            }
            .padding(.top, 14)
            .hairline(.top)
            if !updater.isAvailable {
                NotWiredNote(text: "Updates work in the installed app, not the dev build")
            }
        }
        .disabled(!updater.isAvailable)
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

private struct AboutPane: View {
    @ObservedObject var client: DaemonClient

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 14) {
                ThatThingMark(size: 44, tile: true)
                VStack(alignment: .leading, spacing: 2) {
                    Text("That Thing").textStyle(.heading)
                    Text("Save it now. Find it when it matters.").textStyle(.body, Palette.text2)
                }
            }
            .padding(.bottom, 18)
            SettingRow(title: "App") { RowValue(AppVersion.display) }
            SettingRow(title: "Website") {
                Link("thatthing.app", destination: URL(string: "https://thatthing.app")!)
            }
            SettingRow(title: "Engine") { RowValue(client.status.map { "thing \($0.version)" } ?? "Not running") }
            SettingRow(title: "Diagnostics", detail: "Open the local app and daemon logs.") {
                Button("Show logs") { openLogs() }.buttonStyle(.outlineSmall)
            }
            SettingRow(title: "Typefaces", detail: "Geist and Newsreader, SIL Open Font License") {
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
