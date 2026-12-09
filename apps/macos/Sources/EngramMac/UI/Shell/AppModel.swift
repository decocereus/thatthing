import AppKit
import Combine
import SwiftUI

enum MainTab: String, CaseIterable, Identifiable {
    case ask, brain, library
    var id: String { rawValue }
    var title: String {
        switch self {
        case .ask: "Ask"
        case .brain: "Brain"
        case .library: "Library"
        }
    }
}

enum ThemePreference: String, CaseIterable, Identifiable {
    case light, dark, system
    var id: String { rawValue }
    var title: String {
        switch self {
        case .light: "Light"
        case .dark: "Dark"
        case .system: "Match system"
        }
    }
}

/// App-wide UI state shared by the main window, capture, settings and the menu bar.
@MainActor
final class AppModel: ObservableObject {
    let client: DaemonClient
    let ask: AskModel

    @Published var tab: MainTab = .ask
    @Published var libraryKind: LibraryKind = .all
    @Published var selectedCaptureID: String?
    /// Brain zoom path. "brain", "space:<slug>", "group:<slug>/<path>".
    @Published var brainRoot: String = "brain"
    /// Bumped to ask the Ask box to take focus.
    @Published var focusAskTrigger = 0
    @Published var toast: AppToast?
    @Published var settingsPane: SettingsPane = .general
    @Published var onboardingStep = 0
    /// The capture shortcut in use, and whether the one the user picked was taken by another app.
    @Published var captureShortcut = HotkeyShortcut.savedCapture
    @Published var captureShortcutConflict = false
    @Published var handoffError: String?
    /// In-flight `PATCH /api/config/agent-bridge` so Ask waits for a just-picked menu item.
    private(set) var pendingDefaultPatch: Task<Void, Never>?

    @AppStorage("theme") var themeRaw: String = ThemePreference.system.rawValue {
        didSet { applyTheme() }
    }
    /// Daemon `agent_bridge.default_harness` id (`""` means unset / Automatic).
    @AppStorage("handoffTarget") var handoffRaw: String = ""

    var openSettings: (SettingsPane?) -> Void = { _ in }
    var openCapture: () -> Void = {}
    var openOnboarding: () -> Void = {}
    /// Saves and registers a new capture shortcut. Set by the app delegate.
    var changeCaptureShortcut: (HotkeyShortcut) -> Void = { _ in }
    /// Pauses the global shortcuts while a new one is being recorded.
    var pauseShortcuts: (Bool) -> Void = { _ in }

    init(client: DaemonClient) {
        self.client = client
        ask = AskModel(client: client)
    }

    var theme: ThemePreference {
        get { ThemePreference(rawValue: themeRaw) ?? .system }
        set {
            themeRaw = newValue.rawValue
            objectWillChange.send()
        }
    }

    /// The daemon's configured `agent_bridge.default_harness` id, or `nil` when unset (Automatic).
    /// Setting it writes to `PATCH /api/config/agent-bridge` and reverts with an error on failure.
    var defaultAgentID: String? {
        get {
            let trimmed = handoffRaw.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
        set {
            let next = newValue?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let previous = handoffRaw
            let changed = next != previous
            handoffError = nil
            handoffRaw = next
            objectWillChange.send()
            guard changed else { return }
            let previousTask = pendingDefaultPatch
            pendingDefaultPatch = Task { @MainActor [weak self] in
                await previousTask?.value
                guard let self, self.handoffRaw == next else { return }
                do {
                    _ = try await self.client.patchAgentBridge(defaultHarness: next)
                    self.handoffError = nil
                } catch {
                    if self.handoffRaw == next {
                        self.handoffRaw = previous
                        self.objectWillChange.send()
                    }
                    let msg = "Couldn't save default agent. \(error.localizedDescription)"
                    self.handoffError = msg
                    self.show(msg)
                }
            }
        }
    }

    var defaultAgentDisplayName: String {
        defaultAgentID.map(HandoffTarget.named) ?? "Automatic"
    }

    /// The selected hand-off target when `defaultAgentID` names one of the direct targets.
    var handoffTarget: HandoffTarget? {
        get { defaultAgentID.flatMap(HandoffTarget.init(rawValue:)) }
        set { defaultAgentID = newValue?.rawValue }
    }

    /// Loads `agent_bridge.default_harness` from the daemon (including `nil` / unset and any
    /// valid bridge id like `opencode` or ACP harnesses) so Ask and Settings stay truthful.
    func syncHandoffTargetFromDaemon() async {
        guard let settings = try? await client.fetchSettings() else { return }
        let next = settings.agentBridge.defaultHarness?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if handoffRaw != next {
            handoffRaw = next
            handoffError = nil
            objectWillChange.send()
        }
    }

    func applyTheme() {
        switch theme {
        case .light: NSApp.appearance = NSAppearance(named: .aqua)
        case .dark: NSApp.appearance = NSAppearance(named: .darkAqua)
        case .system: NSApp.appearance = nil
        }
    }

    func reveal(captureID: String) {
        libraryKind = .all
        selectedCaptureID = captureID
        tab = .library
    }

    func show(_ message: String, dot: Color? = nil) {
        let toast = AppToast(message: message, dot: dot)
        withAnimation(Motion.shift) { self.toast = toast }
        Task {
            try? await Task.sleep(for: .seconds(2.4))
            if self.toast?.id == toast.id {
                withAnimation(Motion.shift) { self.toast = nil }
            }
        }
    }

    func spaceName(_ slug: String) -> String {
        client.status?.spaceName(for: slug) ?? Format.titleCase(slug: slug)
    }
}

struct AppToast: Equatable, Identifiable {
    let id = UUID()
    let message: String
    var dot: Color?
}
