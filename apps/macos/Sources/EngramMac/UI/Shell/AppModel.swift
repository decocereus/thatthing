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

@MainActor
final class AppModel: ObservableObject {
    let client: DaemonClient
    let ask: AskModel
    lazy var mobileInbox = MobileInbox(client: client)

    @Published var tab: MainTab = .ask
    @Published var libraryKind: LibraryKind = .all
    @Published var selectedCaptureID: String? {
        didSet { if selectedCaptureID != matchedSource?.id { matchedSource = nil } }
    }
    @Published var matchedSource: SearchHit?
    @Published var brainRoot: String = "brain"
    @Published var focusAskTrigger = 0
    @Published var toast: AppToast?
    @Published var settingsPane: SettingsPane = .general
    @Published var onboardingStep = 0
    @Published var shortcuts = Dictionary(uniqueKeysWithValues: ShortcutAction.allCases.map { ($0, $0.saved()) })
    @Published var unavailable: Set<ShortcutAction> = []
    @Published var recording: ShortcutAction?
    var captureShortcut: HotkeyShortcut { shortcut(.capture) }
    func shortcut(_ action: ShortcutAction) -> HotkeyShortcut { shortcuts[action] ?? action.standard }
    func conflict(for action: ShortcutAction, shortcut: HotkeyShortcut) -> ShortcutAction? {
        ShortcutAction.allCases.first { $0 != action && self.shortcut($0) == shortcut }
    }
    @Published var handoffError: String?
    private(set) var pendingDefaultPatch: Task<Void, Never>?

    @AppStorage("theme") var themeRaw: String = ThemePreference.system.rawValue {
        didSet { applyTheme() }
    }
    @AppStorage("handoffTarget") var handoffRaw: String = ""

    var openSettings: (SettingsPane?) -> Void = { _ in }
    var openCapture: () -> Void = {}
    var showLibraryWindow: () -> Void = {}
    var openOnboarding: () -> Void = {}
    var changeShortcut: (ShortcutAction, HotkeyShortcut) -> Bool = { _, _ in false }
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

    var handoffTarget: HandoffTarget? {
        get { defaultAgentID.flatMap(HandoffTarget.init(rawValue:)) }
        set { defaultAgentID = newValue?.rawValue }
    }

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

    func filterLibrary(by kind: LibraryKind) {
        guard libraryKind != kind else { return }
        libraryKind = kind
        selectedCaptureID = nil
    }

    func reveal(_ hit: SearchHit) {
        reveal(captureID: hit.id)
        matchedSource = hit.sourceAnchor == nil ? nil : hit
    }

    func reveal(captureID: String) {
        matchedSource = nil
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
