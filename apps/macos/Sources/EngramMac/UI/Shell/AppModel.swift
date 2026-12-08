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

    @AppStorage("theme") var themeRaw: String = ThemePreference.system.rawValue {
        didSet { applyTheme() }
    }
    @AppStorage("handoffTarget") var handoffRaw: String = HandoffTarget.claudeCode.rawValue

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
        set { themeRaw = newValue.rawValue; objectWillChange.send() }
    }

    var handoffTarget: HandoffTarget {
        get { HandoffTarget(rawValue: handoffRaw) ?? .claudeCode }
        set { handoffRaw = newValue.rawValue; objectWillChange.send() }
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
