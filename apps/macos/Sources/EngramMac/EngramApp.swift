import AppKit
import SwiftUI

@main
struct EngramMacApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var appDelegate

    var body: some Scene {
        Window("Engram", id: "dashboard") {
            DashboardView(
                client: appDelegate.client,
                onQuickCapture: { appDelegate.captureController.show(targetApp: appDelegate.lastExternalApp) }
            )
        }
        .defaultSize(width: 980, height: 640)
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let client = DaemonClient()
    lazy var captureController = FloatingCaptureController(client: client)
    private var statusItem: NSStatusItem?
    private var hotkey: GlobalHotkey?
    var lastExternalApp: NSRunningApplication?
    private var workspaceObserver: NSObjectProtocol?

    func applicationDidFinishLaunching(_ notification: Notification) {
        setupMenuBar()
        workspaceObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
            if app.bundleIdentifier != Bundle.main.bundleIdentifier {
                Task { @MainActor in
                    self?.lastExternalApp = app
                }
            }
        }
        hotkey = GlobalHotkey { [weak self] in
            guard let self else { return }
            let front = NSWorkspace.shared.frontmostApplication
            let target = (front?.bundleIdentifier == Bundle.main.bundleIdentifier) ? self.lastExternalApp : front
            self.captureController.toggle(targetApp: target)
        }
        Task {
            await client.ensureDaemonRunning()
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let obs = workspaceObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(obs)
        }
        client.stopManagedDaemon()
    }

    private func setupMenuBar() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.image = NSImage(systemSymbolName: "brain.head.profile", accessibilityDescription: "Engram")

        let menu = NSMenu()
        menu.addItem(withTitle: "Quick Capture (⌥⌘E)", action: #selector(openCapture), keyEquivalent: "e")
        menu.addItem(withTitle: "Open Dashboard", action: #selector(openDashboard), keyEquivalent: "d")
        menu.addItem(NSMenuItem.separator())
        menu.addItem(withTitle: "Quit Engram", action: #selector(quitApp), keyEquivalent: "q")

        for mi in menu.items {
            mi.target = self
        }
        item.menu = menu
        statusItem = item
    }

    @objc private func openCapture() {
        let front = NSWorkspace.shared.frontmostApplication
        let target = (front?.bundleIdentifier == Bundle.main.bundleIdentifier) ? lastExternalApp : front
        captureController.show(targetApp: target)
    }

    @objc private func openDashboard() {
        NSApp.activate(ignoringOtherApps: true)
        if let win = NSApp.windows.first(where: { !($0 is CaptureFloatingPanel) }) {
            win.makeKeyAndOrderFront(nil)
        }
    }

    @objc private func quitApp() {
        NSApp.terminate(nil)
    }
}
