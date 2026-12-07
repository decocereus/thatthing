import AppKit
import SwiftUI

@main
enum EngramMain {
    @MainActor
    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(.regular)
        withExtendedLifetime(delegate) {
            app.run()
        }
    }
}

/// What the sidebar can show.
enum SidebarItem: Hashable {
    case all, pinned, inbox, archived
    case kind(CaptureKind)
    case space(String)
    case agents, sync

    var isLibrary: Bool {
        switch self {
        case .agents, .sync: false
        default: true
        }
    }
}

/// Navigation state shared by the dashboard, the HUD, and the menu bar.
@MainActor
final class AppRouter: ObservableObject {
    @Published var sidebar: SidebarItem = .all
    @Published var selectedCaptureID: String?
    /// A capture opened from outside the list. The stream keeps it selected even when its filters hide it.
    @Published var revealedCaptureID: String?
    @Published var sidebarVisible = true
    @Published var isFullScreen = false
    /// Bumped by Find (⌘F). The stream focuses its search field when this changes.
    @Published private(set) var focusSearchTrigger = 0
    /// The last trigger the stream acted on, so a stream that appears later doesn't replay an old one.
    var handledSearchTrigger = 0

    var openCapture: () -> Void = {}
    var openRecall: () -> Void = {}
    var captureContext: (GrabbedContext) -> Void = { _ in }

    func reveal(captureID: String) {
        sidebar = .all
        revealedCaptureID = captureID
        selectedCaptureID = captureID
    }

    /// Shows the library if another page is up, then asks the stream to focus its search field.
    func focusSearch() {
        if !sidebar.isLibrary { sidebar = .all }
        focusSearchTrigger += 1
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate, NSWindowDelegate {
    let client = DaemonClient()
    let router = AppRouter()
    private lazy var hud = FloatingCaptureController(client: client)
    private let hotkeys = GlobalHotkeyCenter()
    private var statusItem: NSStatusItem?
    private var statusLine: NSMenuItem?
    private var dashboardWindow: DashboardWindow?
    private var workspaceObserver: NSObjectProtocol?
    /// The last app that was frontmost before Engram, which is where a capture's context comes from.
    private var lastExternalApp: NSRunningApplication?

    private let ownPID = ProcessInfo.processInfo.processIdentifier

    func applicationDidFinishLaunching(_ notification: Notification) {
        buildMainMenu()
        setupMenuBar()
        trackExternalApps()

        router.openCapture = { [weak self] in self?.showHUD(.capture) }
        router.openRecall = { [weak self] in self?.showHUD(.recall) }
        router.captureContext = { [weak self] context in
            self?.hud.present(mode: .capture, context: context)
        }
        hud.onOpenInApp = { [weak self] id in
            self?.router.reveal(captureID: id)
            self?.showDashboard()
        }

        hotkeys.register(.capture) { [weak self] in
            self?.hud.toggle(mode: .capture, targetApp: self?.captureTarget())
        }
        hotkeys.register(.recall) { [weak self] in
            self?.hud.toggle(mode: .recall, targetApp: self?.captureTarget())
        }

        showDashboard()
        Task {
            await client.ensureDaemonRunning()
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let workspaceObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(workspaceObserver)
        }
        client.stopManagedDaemon()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag { showDashboard() }
        return true
    }

    // MARK: - Capture target

    private func trackExternalApps() {
        if let front = NSWorkspace.shared.frontmostApplication, front.processIdentifier != ownPID {
            lastExternalApp = front
        }
        workspaceObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] note in
            guard let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
            Task { @MainActor in
                guard let self, app.processIdentifier != self.ownPID else { return }
                self.lastExternalApp = app
            }
        }
    }

    /// The frontmost app, or the one used just before Engram when Engram itself is in front.
    private func captureTarget() -> NSRunningApplication? {
        if let front = NSWorkspace.shared.frontmostApplication, front.processIdentifier != ownPID {
            lastExternalApp = front
            return front
        }
        if lastExternalApp?.isTerminated == true {
            lastExternalApp = nil
        }
        return lastExternalApp
    }

    private func showHUD(_ mode: HUDMode) {
        hud.present(mode: mode, targetApp: captureTarget())
    }

    // MARK: - Dashboard window

    private func showDashboard() {
        let isNew = dashboardWindow == nil
        let window = dashboardWindow ?? makeDashboardWindow()
        dashboardWindow = window
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        if isNew {
            // A new window hands focus to its first text field, the search. Start with nothing focused instead.
            DispatchQueue.main.async { window.makeFirstResponder(nil) }
        }
    }

    /// Builds the window by hand: a plain container view with the SwiftUI root pinned to its four edges.
    /// The root can then only ever be as large as the window, whatever its content asks for.
    private func makeDashboardWindow() -> DashboardWindow {
        let window = DashboardWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1280, height: 800),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.title = "Engram"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isMovableByWindowBackground = false
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed
        window.contentMinSize = NSSize(width: 1040, height: 640)
        window.delegate = self

        let hosting = NSHostingView(rootView: DashboardView(client: client, router: router))
        hosting.sizingOptions = []
        hosting.safeAreaRegions = []
        hosting.translatesAutoresizingMaskIntoConstraints = false

        let container = NSView(frame: NSRect(x: 0, y: 0, width: 1280, height: 800))
        container.addSubview(hosting)
        NSLayoutConstraint.activate([
            hosting.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            hosting.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            hosting.topAnchor.constraint(equalTo: container.topAnchor),
            hosting.bottomAnchor.constraint(equalTo: container.bottomAnchor),
        ])
        window.contentView = container

        window.setContentSize(NSSize(width: 1280, height: 800))
        window.center()
        // A new name, so a frame saved by the old broken shell is never restored.
        window.setFrameAutosaveName("EngramMainWindowV2")
        window.layoutTrafficLights()
        return window
    }

    func windowDidResize(_ notification: Notification) {
        dashboardWindow?.layoutTrafficLights()
    }

    func windowWillEnterFullScreen(_ notification: Notification) {
        router.isFullScreen = true
    }

    func windowWillExitFullScreen(_ notification: Notification) {
        router.isFullScreen = false
    }

    func windowDidExitFullScreen(_ notification: Notification) {
        dashboardWindow?.layoutTrafficLights()
    }

    // MARK: - Menu bar

    private func setupMenuBar() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.image = NSImage(systemSymbolName: "brain.head.profile", accessibilityDescription: "Engram")

        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false

        let status = NSMenuItem(title: "Engram", action: nil, keyEquivalent: "")
        status.isEnabled = false
        menu.addItem(status)
        statusLine = status
        menu.addItem(.separator())

        menu.addItem(menuItem("Quick Capture", #selector(openCapture), key: "e", modifiers: [.command, .option]))
        menu.addItem(menuItem("Instant Recall", #selector(openRecall), key: "k", modifiers: [.command, .option]))
        menu.addItem(menuItem("Open Second Brain", #selector(openDashboard), key: "o"))
        menu.addItem(.separator())
        menu.addItem(menuItem("Quit Engram", #selector(quitApp), key: "q"))

        item.menu = menu
        statusItem = item
    }

    /// Refreshes the status line each time the menu opens: a health dot and the capture count.
    func menuNeedsUpdate(_ menu: NSMenu) {
        guard let statusLine else { return }
        let healthy = client.isConnected
        let text: String
        if healthy, let count = client.status?.captureCount {
            text = "\(count.formatted()) \(count == 1 ? "capture" : "captures")  ·  Daemon running"
        } else {
            text = healthy ? "Daemon running" : "Daemon offline"
        }
        let title = NSMutableAttributedString(
            string: "●  ",
            attributes: [
                .foregroundColor: healthy ? NSColor.systemGreen : NSColor.systemRed,
                .font: NSFont.systemFont(ofSize: 9),
                .baselineOffset: 1.5,
            ]
        )
        title.append(NSAttributedString(
            string: text,
            attributes: [.font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.secondaryLabelColor]
        ))
        statusLine.attributedTitle = title
        Task { await client.fetchStatus() }
    }

    private func menuItem(
        _ title: String, _ action: Selector, key: String = "",
        modifiers: NSEvent.ModifierFlags = .command
    ) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = modifiers
        item.target = self
        return item
    }

    // MARK: - Main menu

    /// The app runs without a storyboard or SwiftUI scene, so the menu bar is built here.
    /// The Edit menu is what makes ⌘C, ⌘V, and undo work in text fields.
    private func buildMainMenu() {
        let main = NSMenu()

        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About Engram", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide Engram", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        let hideOthers = appMenu.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
        hideOthers.keyEquivalentModifierMask = [.command, .option]
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit Engram", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        main.addItem(submenu(appMenu, title: "Engram"))

        let fileMenu = NSMenu(title: "File")
        fileMenu.addItem(menuItem("New Capture", #selector(openCapture), key: "n"))
        fileMenu.addItem(menuItem("Quick Capture", #selector(openCapture), key: "e", modifiers: [.command, .option]))
        fileMenu.addItem(menuItem("Instant Recall", #selector(openRecall), key: "k", modifiers: [.command, .option]))
        fileMenu.addItem(.separator())
        fileMenu.addItem(menuItem("Open Second Brain", #selector(openDashboard), key: "o"))
        fileMenu.addItem(withTitle: "Close Window", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        main.addItem(submenu(fileMenu, title: "File"))

        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        let redo = editMenu.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
        redo.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editMenu.addItem(.separator())
        editMenu.addItem(menuItem("Find", #selector(findInLibrary), key: "f"))
        main.addItem(submenu(editMenu, title: "Edit"))

        let viewMenu = NSMenu(title: "View")
        viewMenu.addItem(menuItem("Toggle Sidebar", #selector(toggleSidebar), key: "s", modifiers: [.command, .control]))
        viewMenu.addItem(menuItem("Refresh", #selector(refresh), key: "r"))
        main.addItem(submenu(viewMenu, title: "View"))

        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowMenu.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        main.addItem(submenu(windowMenu, title: "Window"))
        NSApp.windowsMenu = windowMenu

        NSApp.mainMenu = main
    }

    private func submenu(_ menu: NSMenu, title: String) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        menu.title = title
        item.submenu = menu
        return item
    }

    @objc private func openCapture() {
        showHUD(.capture)
    }

    @objc private func openRecall() {
        showHUD(.recall)
    }

    @objc private func openDashboard() {
        showDashboard()
    }

    @objc private func toggleSidebar() {
        showDashboard()
        router.sidebarVisible.toggle()
    }

    @objc private func findInLibrary() {
        showDashboard()
        router.focusSearch()
    }

    @objc private func refresh() {
        Task { await client.refreshAll() }
    }

    @objc private func quitApp() {
        NSApp.terminate(nil)
    }
}

/// The main window. It keeps the traffic lights centered in the 40pt strip the columns share,
/// instead of the 28pt titlebar AppKit lays them out for.
final class DashboardWindow: NSWindow {
    private let firstButtonX: CGFloat = 14
    private let buttonPitch: CGFloat = 20

    /// AppKit puts the buttons back whenever it lays out the titlebar, so this runs again after each resize.
    func layoutTrafficLights() {
        guard !styleMask.contains(.fullScreen),
              NSApp.userInterfaceLayoutDirection == .leftToRight,
              let close = standardWindowButton(.closeButton),
              let minimize = standardWindowButton(.miniaturizeButton),
              let zoom = standardWindowButton(.zoomButton),
              let container = close.superview?.superview
        else { return }

        let height = Theme.Metrics.titlebarHeight
        var frame = container.frame
        frame.size.height = height
        frame.origin.y = self.frame.height - height
        if container.frame != frame {
            container.frame = frame
        }

        let y = ((close.superview?.bounds.height ?? height) - close.frame.height) / 2
        for (index, button) in [close, minimize, zoom].enumerated() {
            let origin = NSPoint(x: firstButtonX + CGFloat(index) * buttonPitch, y: y)
            if button.frame.origin != origin {
                button.setFrameOrigin(origin)
            }
        }
    }
}
