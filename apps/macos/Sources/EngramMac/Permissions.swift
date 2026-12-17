import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

/// The macOS privacy permissions That Thing uses, asked for in context the first time a feature needs one.
enum AppPermission: String, CaseIterable, Identifiable {
    case accessibility
    case screenRecording
    case automation

    var id: String { rawValue }

    var title: String {
        switch self {
        case .accessibility: "Accessibility"
        case .screenRecording: "Screen Recording"
        case .automation: "Automation"
        }
    }

    var why: String {
        switch self {
        case .accessibility:
            "So capture can pick up the page and the text you selected. Nothing is read until you press the shortcut."
        case .screenRecording:
            "So screenshots you take from capture include other apps' windows, not just the desktop."
        case .automation:
            "So a page saves with its real address. macOS asks once per browser, the first time you capture from it."
        }
    }

    var settingsURL: URL? {
        let anchor =
            switch self {
            case .accessibility: "Privacy_Accessibility"
            case .screenRecording: "Privacy_ScreenCapture"
            case .automation: "Privacy_Automation"
            }
        return URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)")
    }

    /// Live status. Automation is granted per browser, so there is no single answer to read.
    var isGranted: Bool? {
        switch self {
        case .accessibility: AXIsProcessTrusted()
        case .screenRecording: CGPreflightScreenCaptureAccess()
        case .automation: nil
        }
    }

    /// Shows the system prompt where macOS has one, then opens the matching System Settings list.
    func requestAndOpenSettings() {
        guard !DevSpace.isOn else { return }
        switch self {
        case .accessibility: ContextGrabber.requestAccessibilityPermission()
        case .screenRecording: CGRequestScreenCaptureAccess()
        case .automation: break
        }
        if let settingsURL { NSWorkspace.shared.open(settingsURL) }
    }
}

struct AutomationDenial: Equatable {
    let appName: String
    let bundleID: String
    let at: Date

    var notice: String {
        "Allow That Thing to read \(appName)'s tab in System Settings > Privacy & Security > Automation."
    }
}

/// One-time permission prompts and the last Automation denial, remembered in UserDefaults so each
/// explanation shows once rather than on every capture.
struct PermissionPrompts {
    static let accessibilityPromptedKey = "permissions.accessibilityPrompted"
    static let screenRecordingPromptedKey = "permissions.screenRecordingPrompted"
    static let automationDenialKey = "permissions.automationDenial"
    static let automationNoticedKey = "permissions.automationNoticed"

    /// AppleScript's errAEEventNotPermitted: the user (or MDM) said no in the Automation prompt.
    static let automationDeniedError = -1743

    let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    static func isAutomationDenied(errorNumber: Int?) -> Bool {
        errorNumber == automationDeniedError
    }

    /// True once: the first capture opened with context attach on while Accessibility is off.
    func claimAccessibilityPrompt(trusted: Bool, attachContext: Bool) -> Bool {
        guard attachContext, !trusted, !defaults.bool(forKey: Self.accessibilityPromptedKey) else { return false }
        defaults.set(true, forKey: Self.accessibilityPromptedKey)
        return true
    }

    /// True once: the first capture screenshot taken without Screen Recording.
    func claimScreenRecordingPrompt(granted: Bool) -> Bool {
        guard !granted, !defaults.bool(forKey: Self.screenRecordingPromptedKey) else { return false }
        defaults.set(true, forKey: Self.screenRecordingPromptedKey)
        return true
    }

    /// Only writes a small dictionary, so it is safe on the capture hotkey path.
    func recordAutomationDenial(appName: String, bundleID: String, at date: Date = Date()) {
        defaults.set(
            ["app": appName, "bundle_id": bundleID, "at": date.timeIntervalSince1970],
            forKey: Self.automationDenialKey)
    }

    /// A browser answered, so a denial recorded for it earlier no longer applies.
    func recordAutomationAllowed(bundleID: String) {
        guard lastAutomationDenial?.bundleID == bundleID else { return }
        defaults.removeObject(forKey: Self.automationDenialKey)
        var noticed = noticedBundles
        noticed.remove(bundleID)
        defaults.set(Array(noticed).sorted(), forKey: Self.automationNoticedKey)
    }

    var lastAutomationDenial: AutomationDenial? {
        guard let raw = defaults.dictionary(forKey: Self.automationDenialKey),
            let app = raw["app"] as? String, let bundle = raw["bundle_id"] as? String,
            let at = raw["at"] as? Double
        else { return nil }
        return AutomationDenial(appName: app, bundleID: bundle, at: Date(timeIntervalSince1970: at))
    }

    /// The recorded denial if its browser has not been explained yet. Marks it explained.
    func claimAutomationNotice() -> AutomationDenial? {
        guard let denial = lastAutomationDenial, !noticedBundles.contains(denial.bundleID) else { return nil }
        var noticed = noticedBundles
        noticed.insert(denial.bundleID)
        defaults.set(Array(noticed).sorted(), forKey: Self.automationNoticedKey)
        return denial
    }

    private var noticedBundles: Set<String> {
        Set(defaults.stringArray(forKey: Self.automationNoticedKey) ?? [])
    }
}

enum PermissionNotice {
    static let screenRecording =
        "Allow Screen Recording so screenshots include other apps' windows. System Settings > Privacy & Security > Screen Recording."
}
