import AppKit
import SwiftUI

@main
enum EngramMain {
    @MainActor
    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(DevSpace.isOn ? .accessory : .regular)
        withExtendedLifetime(delegate) {
            app.run()
        }
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate, NSWindowDelegate {
    let client = DaemonClient()
    lazy var app = AppModel(client: client)
    private lazy var capture = CaptureController(app: app)
    private let toast = MenuBarToast()
    private let hotkeys = GlobalHotkeyCenter()
    private var statusItem: NSStatusItem?
    private var statusLine: NSMenuItem?
    private var mainWindow: MainWindow?
    private var settingsWindow: NSWindow?
    private var onboardingWindow: NSWindow?
    private var workspaceObserver: NSObjectProtocol?
    /// The last app in front before Engram. Capture reads its tab and selection.
    private var lastExternalApp: NSRunningApplication?
    private let ownPID = ProcessInfo.processInfo.processIdentifier

    /// The capture shortcut that is actually registered. ⌥⌘E when ⌥Space is taken.
    private(set) var activeCaptureShortcut = HotkeyShortcut.savedCapture
    private(set) var captureShortcutConflict = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        Diagnostics.log("app_launched", fields: [
            "version": AppVersion.display,
            "dev_space": DevSpace.isOn ? "1" : "0",
        ])
        Typeface.registerBundledFonts()
        NSApp.applicationIconImage = OrbitMark.appIconImage()
        app.applyTheme()
        buildMainMenu()
        if !DevSpace.isOn { setupMenuBar() }
        trackExternalApps()

        app.openSettings = { [weak self] pane in self?.showSettings(pane) }
        app.openCapture = { [weak self] in self?.showCapture() }
        app.openOnboarding = { [weak self] in self?.showOnboarding() }
        app.changeCaptureShortcut = { [weak self] shortcut in
            HotkeyShortcut.savedCapture = shortcut
            guard let self else { return }
            if DevSpace.isOn {
                self.app.captureShortcut = shortcut
            } else {
                self.registerCaptureShortcut(shortcut)
            }
        }
        app.pauseShortcuts = { [weak self] paused in
            guard let self, !DevSpace.isOn else { return }
            if paused { self.hotkeys.unregister("capture") } else { self.registerCaptureShortcut(HotkeyShortcut.savedCapture) }
        }
        capture.confirm = { [weak self] prefix, name, count, tint in
            self?.confirmSave(prefix: prefix, name: name, count: count, tint: tint)
        }

        if !DevSpace.isOn { registerShortcuts() }

        if let raw = ProcessInfo.processInfo.environment["ENGRAM_START_TAB"], let tab = MainTab(rawValue: raw) {
            app.tab = tab
        }
        if UserDefaults.standard.bool(forKey: "onboarded") || ProcessInfo.processInfo.environment["ENGRAM_SKIP_ONBOARDING"] != nil {
            showMain()
        } else {
            showOnboarding()
        }
        Task {
            await client.ensureDaemonRunning()
            await app.syncHandoffTargetFromDaemon()
        }
        openDevHooks()
    }

    private func registerShortcuts() {
        registerCaptureShortcut(HotkeyShortcut.savedCapture)
        hotkeys.register("recall", .recall) { [weak self] in
            guard let self else { return }
            self.app.tab = .ask
            self.showMain()
            self.app.focusAskTrigger += 1
        }
    }

    /// Dev-only: lets screenshot scripts open surfaces without driving the UI.
    private func openDevHooks() {
        let env = ProcessInfo.processInfo.environment
        if env["ENGRAM_DEV_CAPTURE"] != nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.2) { [weak self] in
                guard let self else { return }
                self.capture.show(context: nil)
                if let text = env["ENGRAM_DEV_CAPTURE_TEXT"] { self.capture.model.text = text }
                if let url = env["ENGRAM_DEV_CAPTURE_URL"] { self.capture.model.attachLink(url, title: nil) }
            }
        }
        if let pane = env["ENGRAM_DEV_SETTINGS"].flatMap(SettingsPane.init(rawValue:)) {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in self?.showSettings(pane) }
        }
        if let raw = env["ENGRAM_DEV_ONBOARDING"], let step = Int(raw) {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
                self?.app.onboardingStep = step
                self?.showOnboarding()
            }
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let workspaceObserver { NSWorkspace.shared.notificationCenter.removeObserver(workspaceObserver) }
        client.stopManagedDaemon()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag { showMain() }
        return true
    }

    // MARK: - Capture shortcut

    /// Registers the capture shortcut. Returns false when another app owns it.
    @discardableResult
    func registerCaptureShortcut(_ shortcut: HotkeyShortcut) -> Bool {
        let handler: () -> Void = { [weak self] in
            guard let self else { return }
            self.capture.toggle(targetApp: self.captureTarget())
        }
        hotkeys.unregister("capture")
        if hotkeys.register("capture", shortcut, handler: handler) {
            activeCaptureShortcut = shortcut
            captureShortcutConflict = false
        } else {
            captureShortcutConflict = true
            Diagnostics.log("hotkey_conflict", level: "warn", fields: ["shortcut": shortcut.display])
            if shortcut != .captureFallback, hotkeys.register("capture", .captureFallback, handler: handler) {
                activeCaptureShortcut = .captureFallback
            }
        }
        app.captureShortcut = activeCaptureShortcut
        app.captureShortcutConflict = captureShortcutConflict
        return !captureShortcutConflict
    }

    private func showCapture() {
        capture.show(context: CaptureSettings.attachContext ? ContextGrabber.capture(targetApp: captureTarget()) : nil)
    }

    private func confirmSave(prefix: String, name: String?, count: Int?, tint: Color) {
        let anchor = statusItem?.button?.window?.frame
        toast.show(prefix: prefix, name: name, count: count, tint: tint, below: anchor)
        bumpGlyph(tint: NSColor(tint))
    }

    /// The menu bar glyph swells once and its core takes the area's colour for the toast's life.
    private func bumpGlyph(tint: NSColor) {
        guard let button = statusItem?.button else { return }
        button.image = OrbitMark.menuBarImage(coreFill: tint)
        if !Motion.reduceMotion, let layer = button.layer {
            let bump = CAKeyframeAnimation(keyPath: "transform.scale")
            bump.values = [1, 1.25, 1]
            bump.duration = 0.3
            bump.timingFunction = CAMediaTimingFunction(name: .easeOut)
            layer.anchorPoint = CGPoint(x: 0.5, y: 0.5)
            layer.position = CGPoint(x: button.bounds.midX, y: button.bounds.midY)
            layer.add(bump, forKey: "bump")
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.1) { [weak self] in
            self?.statusItem?.button?.image = OrbitMark.menuBarImage()
        }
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

    private func captureTarget() -> NSRunningApplication? {
        if let front = NSWorkspace.shared.frontmostApplication, front.processIdentifier != ownPID {
            lastExternalApp = front
            return front
        }
        if lastExternalApp?.isTerminated == true { lastExternalApp = nil }
        // From inside Engram the thought is about nothing on screen, so grab no context.
        return nil
    }

    // MARK: - Windows

    func showMain() {
        let isNew = mainWindow == nil
        let window = mainWindow ?? makeMainWindow()
        mainWindow = window
        DevSpace.activate()
        DevSpace.show(window)
        if isNew { window.layoutTrafficLights() }
    }

    private func makeMainWindow() -> MainWindow {
        let window = MainWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1180, height: 760),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.title = "Engram"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed
        window.contentMinSize = NSSize(width: 760, height: 520)
        window.delegate = self
        window.backgroundColor = NSColor(Palette.ground)
        window.contentView = pinnedHost(MainShell(app: app, client: client), size: NSSize(width: 1180, height: 760))
        window.setContentSize(NSSize(width: 1180, height: 760))
        window.center()
        window.setFrameAutosaveName("EngramMainWindowGQ")
        return window
    }

    func showSettings(_ pane: SettingsPane?) {
        let window = settingsWindow ?? makeSettingsWindow()
        settingsWindow = window
        if let pane { app.settingsPane = pane }
        DevSpace.activate()
        DevSpace.show(window)
        (window as? MainWindow)?.layoutTrafficLights()
    }

    private func makeSettingsWindow() -> NSWindow {
        let size = NSSize(width: 760, height: 520)
        let window = MainWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.titled, .closable, .miniaturizable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.trafficLightTop = 14
        window.title = "Settings"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed
        window.delegate = self
        window.backgroundColor = NSColor(Palette.ground)
        window.contentView = pinnedHost(SettingsView(app: app, client: client, delegate: self), size: size)
        window.setContentSize(size)
        window.center()
        return window
    }

    func showOnboarding() {
        let window = onboardingWindow ?? makeOnboardingWindow()
        onboardingWindow = window
        DevSpace.activate()
        DevSpace.show(window)
        (window as? MainWindow)?.layoutTrafficLights()
    }

    private func makeOnboardingWindow() -> NSWindow {
        let size = NSSize(width: 640, height: 480)
        let window = MainWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.trafficLightTop = 14
        window.title = "Welcome to Engram"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        window.isMovableByWindowBackground = true
        window.delegate = self
        window.backgroundColor = NSColor(Palette.ground)
        window.contentView = pinnedHost(OnboardingView(app: app, client: client, delegate: self) { [weak self] in
            UserDefaults.standard.set(true, forKey: "onboarded")
            self?.onboardingWindow?.close()
            self?.showMain()
        }, size: size)
        window.setContentSize(size)
        window.center()
        return window
    }

    /// A plain container with the SwiftUI root pinned to its edges, so the root is never larger than the window.
    private func pinnedHost<V: View>(_ root: V, size: NSSize) -> NSView {
        let hosting = NSHostingView(rootView: root)
        hosting.sizingOptions = []
        hosting.safeAreaRegions = []
        hosting.translatesAutoresizingMaskIntoConstraints = false
        let container = NSView(frame: NSRect(origin: .zero, size: size))
        container.addSubview(hosting)
        NSLayoutConstraint.activate([
            hosting.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            hosting.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            hosting.topAnchor.constraint(equalTo: container.topAnchor),
            hosting.bottomAnchor.constraint(equalTo: container.bottomAnchor),
        ])
        return container
    }

    func windowDidResize(_ notification: Notification) {
        (notification.object as? MainWindow)?.layoutTrafficLights()
    }

    func windowDidExitFullScreen(_ notification: Notification) {
        (notification.object as? MainWindow)?.layoutTrafficLights()
    }

    func windowDidBecomeKey(_ notification: Notification) {
        (notification.object as? MainWindow)?.layoutTrafficLights()
    }

    // MARK: - Menu bar

    private func setupMenuBar() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.image = OrbitMark.menuBarImage()
        item.button?.wantsLayer = true
        item.button?.setAccessibilityLabel("Engram")

        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false
        let status = NSMenuItem(title: "Engram", action: nil, keyEquivalent: "")
        status.isEnabled = false
        menu.addItem(status)
        statusLine = status
        menu.addItem(.separator())
        menu.addItem(menuItem("Capture", #selector(openCaptureAction)))
        menu.addItem(menuItem("Ask", #selector(openAskAction), key: "k", modifiers: [.command, .option]))
        menu.addItem(menuItem("Open Engram", #selector(openMainAction), key: "o"))
        menu.addItem(.separator())
        menu.addItem(menuItem("Settings…", #selector(openSettingsAction), key: ","))
        menu.addItem(menuItem("Quit Engram", #selector(quitAction), key: "q"))
        item.menu = menu
        statusItem = item
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        if let capture = menu.items.first(where: { $0.action == #selector(openCaptureAction) }) {
            capture.title = "Capture    \(activeCaptureShortcut.display)"
        }
        guard let statusLine else { return }
        let healthy = client.isConnected
        let text: String
        if healthy, let count = client.status?.captureCount {
            text = "\(count.formatted()) \(count == 1 ? "save" : "saves")"
        } else {
            text = healthy ? "Running" : "Not running"
        }
        statusLine.attributedTitle = NSAttributedString(string: text, attributes: [
            .font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.secondaryLabelColor,
        ])
        Task { await client.fetchStatus() }
    }

    private func menuItem(_ title: String, _ action: Selector, key: String = "", modifiers: NSEvent.ModifierFlags = .command) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = modifiers
        item.target = self
        return item
    }

    // MARK: - Main menu

    private func buildMainMenu() {
        let main = NSMenu()

        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About Engram", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(menuItem("Settings…", #selector(openSettingsAction), key: ","))
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide Engram", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        let hideOthers = appMenu.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
        hideOthers.keyEquivalentModifierMask = [.command, .option]
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit Engram", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        main.addItem(submenu(appMenu, title: "Engram"))

        let fileMenu = NSMenu(title: "File")
        fileMenu.addItem(menuItem("Capture", #selector(openCaptureAction), key: "n"))
        fileMenu.addItem(.separator())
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
        main.addItem(submenu(editMenu, title: "Edit"))

        let viewMenu = NSMenu(title: "View")
        viewMenu.addItem(menuItem("Ask", #selector(tabAsk), key: "1"))
        viewMenu.addItem(menuItem("Brain", #selector(tabBrain), key: "2"))
        viewMenu.addItem(menuItem("Library", #selector(tabLibrary), key: "3"))
        viewMenu.addItem(.separator())
        viewMenu.addItem(menuItem("Refresh", #selector(refreshAction), key: "r"))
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

    @objc private func openCaptureAction() { showCapture() }
    @objc private func openAskAction() { app.tab = .ask; showMain(); app.focusAskTrigger += 1 }
    @objc private func openMainAction() { showMain() }
    @objc private func openSettingsAction() { showSettings(nil) }
    @objc private func quitAction() { NSApp.terminate(nil) }
    @objc private func tabAsk() { app.tab = .ask; showMain() }
    @objc private func tabBrain() { app.tab = .brain; showMain() }
    @objc private func tabLibrary() { app.tab = .library; showMain() }
    @objc private func refreshAction() { Task { await client.refreshAll() } }
}

/// A window whose traffic lights sit centred in the 42pt bar at 14pt from the edge, as in the design.
final class MainWindow: NSWindow {
    /// Centre line of the lights, from the top.
    var trafficLightTop: CGFloat = ShellMetrics.barHeight / 2 - 7
    private let firstButtonX: CGFloat = 14
    private let buttonPitch: CGFloat = 20

    func layoutTrafficLights() {
        guard !styleMask.contains(.fullScreen),
              let close = standardWindowButton(.closeButton),
              let minimize = standardWindowButton(.miniaturizeButton),
              let zoom = standardWindowButton(.zoomButton),
              let container = close.superview?.superview
        else { return }
        let height = trafficLightTop * 2 + close.frame.height
        var frame = container.frame
        frame.size.height = height
        frame.origin.y = self.frame.height - height
        if container.frame != frame { container.frame = frame }
        let y = ((close.superview?.bounds.height ?? height) - close.frame.height) / 2
        for (index, button) in [close, minimize, zoom].enumerated() {
            let origin = NSPoint(x: firstButtonX + CGFloat(index) * buttonPitch, y: y)
            if button.frame.origin != origin { button.setFrameOrigin(origin) }
        }
    }
}
