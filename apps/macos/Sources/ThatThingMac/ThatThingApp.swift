import AppKit
import Darwin
import SwiftUI

@main
enum ThatThingMain {
    @MainActor
    static func main() {
        signal(SIGPIPE, SIG_IGN)
        let app = NSApplication.shared
        if let snapshotDir = ProcessInfo.processInfo.environment["THATTHING_DEV_SNAPSHOT_DIR"], !snapshotDir.isEmpty {
            app.setActivationPolicy(.prohibited)
            do {
                try UISnapshotRenderer.renderAll(to: snapshotDir)
                exit(0)
            } catch {
                fputs("UISnapshotRenderer failed: \(error.localizedDescription)\n", stderr)
                exit(1)
            }
        }
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(DevSpace.isOn ? .accessory : .regular)
        withExtendedLifetime(delegate) {
            app.run()
        }
    }
}

struct DockVisibility {
    static let keepInDockKey = "keepInDock"

    // Hidden and minimized windows stay open. Floating capture and recall panels never count.
    var openWindows = Set<NSWindow>()

    func activationPolicy(inDevSpace: Bool, defaults: UserDefaults = .standard) -> NSApplication.ActivationPolicy {
        if inDevSpace { return .accessory }
        return !openWindows.isEmpty || defaults.bool(forKey: Self.keepInDockKey) ? .regular : .accessory
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate, NSWindowDelegate {
    let client = DaemonClient()
    lazy var app = AppModel(client: client)
    private lazy var capture = CaptureController(app: app)
    private lazy var recallPanel = RecallController(app: app)
    private let toast = MenuBarToast()
    private let hotkeys = GlobalHotkeyCenter()
    private var statusItem: NSStatusItem?
    private var statusLine: NSMenuItem?
    private var focusStatusLine: NSMenuItem?
    private var focusToggleItem: NSMenuItem?
    private var mainWindow: MainWindow?
    private var settingsWindow: NSWindow?
    private var focusWindow: NSWindow?
    private var onboardingWindow: NSWindow?
    private var dock = DockVisibility()
    private let ownPID = ProcessInfo.processInfo.processIdentifier

    func applicationDidFinishLaunching(_ notification: Notification) {
        Diagnostics.log(
            "app_launched",
            fields: [
                "version": AppVersion.display,
                "dev_space": DevSpace.isOn ? "1" : "0",
            ])
        Typeface.registerBundledFonts()
        NSApp.applicationIconImage = ThatThingMark.appIconImage()
        app.applyTheme()
        AppUpdater.shared.start()
        buildMainMenu()
        if !DevSpace.isOn { setupMenuBar() }

        app.openSettings = { [weak self] pane in self?.showSettings(pane) }
        app.showLibraryWindow = { [weak self] in self?.showMain() }
        app.openCapture = { [weak self] in self?.showCapture() }
        app.openOnboarding = { [weak self] in self?.showOnboarding() }
        WeeklyReview.onOpen = { [weak self] in
            self?.app.tab = .library
            self?.showMain()
        }
        WeeklyReview.installDelegate()
        app.changeShortcut = { [weak self] action, shortcut in
            guard let self, self.app.conflict(for: action, shortcut: shortcut) == nil else { return false }
            if !DevSpace.isOn {
                guard self.install(action, shortcut) else { return false }
                action.save(shortcut)
            }
            self.app.shortcuts[action] = shortcut
            self.app.unavailable.remove(action)
            return true
        }
        app.pauseShortcuts = { [weak self] paused in
            guard let self, !DevSpace.isOn else { return }
            if paused {
                for action in ShortcutAction.allCases { self.hotkeys.unregister(action.rawValue) }
            } else {
                self.registerShortcuts()
            }
        }
        capture.confirm = { [weak self] prefix, name, count, tint in
            self?.confirmSave(prefix: prefix, name: name, count: count, tint: tint)
        }
        capture.notify = { [weak self] text in
            guard let self else { return }
            self.toast.notice(text, below: self.statusItem?.button?.window?.frame)
        }

        if !DevSpace.isOn { registerShortcuts() }

        if let raw = ProcessInfo.processInfo.environment["THATTHING_START_TAB"], let tab = MainTab(rawValue: raw) {
            app.tab = tab
        }
        if client.isRemote || UserDefaults.standard.bool(forKey: "onboarded")
            || ProcessInfo.processInfo.environment["THATTHING_SKIP_ONBOARDING"] != nil
        {
            showMain()
        } else {
            showOnboarding()
        }
        Task {
            await client.ensureDaemonRunning()
            await app.syncHandoffTargetFromDaemon()
            if !DevSpace.isOn && !client.isRemote { app.mobileInbox.start() }
        }
        openDevHooks()
    }

    private func registerShortcuts() {
        app.unavailable = []
        for action in ShortcutAction.allCases {
            let chosen = action.saved()
            app.shortcuts[action] = chosen
            guard !install(action, chosen) else { continue }
            if action == .capture, chosen != .captureFallback,
                app.conflict(for: action, shortcut: .captureFallback) == nil, install(action, .captureFallback)
            {
                app.shortcuts[action] = .captureFallback
            } else {
                app.unavailable.insert(action)
            }
            Diagnostics.log("hotkey_conflict", level: "warn", fields: ["shortcut": chosen.display])
        }
    }

    private func install(_ action: ShortcutAction, _ shortcut: HotkeyShortcut) -> Bool {
        hotkeys.register(action.rawValue, shortcut) { [weak self] in
            guard let self else { return }
            switch action {
            case .capture:
                self.recallPanel.hide()
                self.capture.toggle(targetApp: self.captureTarget())
            case .recallContext: self.openRecallAction()
            case .recall: self.openAskAction()
            }
        }
    }

    private func openDevHooks() {
        let env = ProcessInfo.processInfo.environment
        if DevSpace.isOn, let text = env["THATTHING_DEV_RECALL"] {
            Task {
                await client.fetchStatus()
                recallPanel.show(
                    GrabbedContext(
                        url: env["THATTHING_DEV_RECALL_URL"], title: "Sample page", text: "", sourceApp: "Browser", selectedText: text))
            }
        }
        if env["THATTHING_DEV_CAPTURE"] != nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.2) { [weak self] in
                guard let self else { return }
                self.capture.show(context: nil)
                if let text = env["THATTHING_DEV_CAPTURE_TEXT"] { self.capture.model.text = text }
                if let url = env["THATTHING_DEV_CAPTURE_URL"] { self.capture.model.attachLink(url, title: nil) }
            }
        }
        if let pane = env["THATTHING_DEV_SETTINGS"].flatMap(SettingsPane.init(rawValue:)) {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in self?.showSettings(pane) }
        }
        if let raw = env["THATTHING_DEV_ONBOARDING"], let step = Int(raw) {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
                self?.app.onboardingStep = step
                self?.showOnboarding()
            }
        }
        if let dir = env["THATTHING_DEV_WINDOW_SNAPSHOT"], !dir.isEmpty {
            Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.writeOnboardingSnapshot(to: dir) }
            }
        }
    }

    /// Dev only: writes the onboarding window as a 2x PNG so an offscreen run can be checked.
    private func writeOnboardingSnapshot(to dir: String) {
        guard let view = onboardingWindow?.contentView, onboardingWindow?.isVisible == true else { return }
        let size = view.bounds.size
        guard
            let rep = NSBitmapImageRep(
                bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2), pixelsHigh: Int(size.height * 2),
                bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
        else { return }
        rep.size = size
        view.cacheDisplay(in: view.bounds, to: rep)
        guard let png = rep.representation(using: .png, properties: [:]) else { return }
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        let url = URL(fileURLWithPath: dir).appendingPathComponent("onboarding-step-\(app.onboardingStep).png")
        try? png.write(to: url)
    }

    func applicationWillTerminate(_ notification: Notification) {
        client.stopManagedDaemon()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag || dock.openWindows.isEmpty { showMain() }
        return true
    }

    private func showCapture() {
        let context: GrabbedContext? =
            CaptureSettings.attachContext
            ? captureTarget().map { ContextGrabber.capture(targetApp: $0) }
            : nil
        capture.show(context: context)
    }

    private func confirmSave(prefix: String, name: String?, count: Int?, tint: Color) {
        let anchor = statusItem?.button?.window?.frame
        toast.show(prefix: prefix, name: name, count: count, tint: tint, below: anchor)
        bumpGlyph(tint: NSColor(tint))
    }

    private func bumpGlyph(tint: NSColor) {
        guard let button = statusItem?.button else { return }
        button.image = ThatThingMark.menuBarImage(coreFill: tint)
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
            self?.statusItem?.button?.image = ThatThingMark.menuBarImage()
        }
    }

    private func captureTarget() -> NSRunningApplication? {
        if let front = NSWorkspace.shared.frontmostApplication, front.processIdentifier != ownPID {
            return front
        }
        return nil
    }

    private func updateDockVisibility() {
        let policy = dock.activationPolicy(inDevSpace: DevSpace.isOn)
        if NSApp.activationPolicy() != policy { NSApp.setActivationPolicy(policy) }
    }

    private func showWindow(_ window: NSWindow) {
        dock.openWindows.insert(window)
        updateDockVisibility()
        DevSpace.activate()
        DevSpace.show(window)
    }

    func windowWillClose(_ notification: Notification) {
        guard let window = notification.object as? NSWindow, dock.openWindows.remove(window) != nil else { return }
        // Let the close finish and any replacement window (such as after onboarding) open first.
        DispatchQueue.main.async { [weak self] in self?.updateDockVisibility() }
    }

    func showMain() {
        let isNew = mainWindow == nil
        let window = mainWindow ?? makeMainWindow()
        mainWindow = window
        showWindow(window)
        if isNew { window.layoutTrafficLights() }
    }

    private func makeMainWindow() -> MainWindow {
        let window = MainWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1180, height: 760),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.title = "That Thing"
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
        window.setFrameAutosaveName("ThatThingMainWindowGQ")
        return window
    }

    func showSettings(_ pane: SettingsPane?) {
        let window = settingsWindow ?? makeSettingsWindow()
        settingsWindow = window
        if let pane { app.settingsPane = pane }
        showWindow(window)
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
        window.contentView = pinnedHost(SettingsView(app: app, client: client), size: size)
        window.setContentSize(size)
        window.center()
        return window
    }

    func showOnboarding() {
        let window = onboardingWindow ?? makeOnboardingWindow()
        onboardingWindow = window
        showWindow(window)
        (window as? MainWindow)?.layoutTrafficLights()
    }

    private func makeOnboardingWindow() -> NSWindow {
        let size = OnboardingView.windowSize
        let window = MainWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.trafficLightTop = 14
        window.title = "Welcome to That Thing"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        window.isMovableByWindowBackground = true
        window.delegate = self
        window.backgroundColor = NSColor(Palette.ground)
        window.contentView = pinnedHost(
            OnboardingView(app: app, client: client) { [weak self] in
                UserDefaults.standard.set(true, forKey: "onboarded")
                self?.onboardingWindow?.close()
                self?.showMain()
            }, size: size)
        window.setContentSize(size)
        window.center()
        return window
    }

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

    private func setupMenuBar() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.image = ThatThingMark.menuBarImage()
        item.button?.wantsLayer = true
        item.button?.setAccessibilityLabel("That Thing")

        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false
        let status = NSMenuItem(title: "That Thing", action: nil, keyEquivalent: "")
        status.isEnabled = false
        menu.addItem(status)
        statusLine = status
        menu.addItem(.separator())
        menu.addItem(menuItem("Capture", #selector(openCaptureAction)))
        menu.addItem(menuItem("Recall selection", #selector(openRecallAction)))
        menu.addItem(menuItem("Ask", #selector(openAskAction)))
        menu.addItem(menuItem("Open That Thing", #selector(openMainAction), key: "o"))
        menu.addItem(.separator())
        let focusStatus = NSMenuItem(title: "Focus: Shadow", action: nil, keyEquivalent: "")
        focusStatus.isEnabled = false
        menu.addItem(focusStatus)
        focusStatusLine = focusStatus
        menu.addItem(menuItem("Mark Focus Done (+1)", #selector(focusDoneAction)))
        menu.addItem(menuItem("Mark Focus Still Pending", #selector(focusPendingAction)))
        menu.addItem(menuItem("Grant 2h Focus Pass", #selector(focusPassAction)))
        let pauseToggle = menuItem("Pause Focus Today", #selector(focusTogglePauseAction))
        menu.addItem(pauseToggle)
        focusToggleItem = pauseToggle
        menu.addItem(menuItem("Focus Diagnostics…", #selector(openFocusDiagnosticsAction)))
        menu.addItem(.separator())
        let updates = checkForUpdatesItem()
        updates.isEnabled = AppUpdater.shared.isAvailable
        menu.addItem(updates)
        menu.addItem(menuItem("Settings…", #selector(openSettingsAction), key: ","))
        menu.addItem(menuItem("Quit That Thing", #selector(quitAction), key: "q"))
        item.menu = menu
        statusItem = item
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        let items: [(ShortcutAction, Selector)] = [
            (.capture, #selector(openCaptureAction)), (.recallContext, #selector(openRecallAction)), (.recall, #selector(openAskAction)),
        ]
        for (action, selector) in items {
            let hint = app.unavailable.contains(action) ? "" : "    " + app.shortcut(action).display
            menu.items.first { $0.action == selector }?.title = action.title + hint
        }
        guard let statusLine else { return }
        let healthy = client.isConnected
        let hostPrefix = client.isRemote ? "Remote (\(client.remoteHostLabel ?? "host")) · " : ""
        let text: String
        if healthy, let count = client.status?.captureCount {
            text = "\(hostPrefix)\(count.formatted()) \(count == 1 ? "save" : "saves")"
        } else {
            text = healthy ? "\(hostPrefix)Running" : (client.isRemote ? "\(hostPrefix)Offline" : "Not running")
        }
        statusLine.attributedTitle = NSAttributedString(
            string: text,
            attributes: [
                .font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.secondaryLabelColor,
            ])
        Task {
            await client.fetchStatus()
            await client.fetchFocusStatus()
        }
        updateFocusMenuItems()
    }

    private func updateFocusMenuItems() {
        if let focusStatusLine {
            let line: String
            if let focus = client.focusStatus, let primary = focus.primaryCommitment {
                let passTag = focus.activePasses.first.map { " · Pass \($0.remainingMinutes)m" } ?? ""
                line = "Focus (\(focus.mode.capitalized)): \(primary.shortStatus)\(passTag)"
            } else {
                line = "Focus: Not configured"
            }
            focusStatusLine.attributedTitle = NSAttributedString(
                string: line,
                attributes: [
                    .font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.secondaryLabelColor,
                ])
        }
        if let focusToggleItem {
            let isPaused = client.focusStatus?.mode == "paused"
            focusToggleItem.title = isPaused ? "Resume Focus" : "Pause Focus"
        }
    }

    func showFocusDiagnostics() {
        let window = focusWindow ?? makeFocusWindow()
        focusWindow = window
        showWindow(window)
        (window as? MainWindow)?.layoutTrafficLights()
    }

    private func makeFocusWindow() -> NSWindow {
        let size = NSSize(width: 680, height: 500)
        let window = MainWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.trafficLightTop = 14
        window.title = "Focus Diagnostics"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed
        window.delegate = self
        window.backgroundColor = NSColor(Palette.ground)
        window.contentView = pinnedHost(FocusDiagnosticsView(client: client), size: size)
        window.setContentSize(size)
        window.center()
        return window
    }

    private func menuItem(_ title: String, _ action: Selector, key: String = "", modifiers: NSEvent.ModifierFlags = .command) -> NSMenuItem
    {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = modifiers
        item.target = self
        return item
    }

    private func checkForUpdatesItem() -> NSMenuItem {
        let item = NSMenuItem(title: "Check for Updates…", action: #selector(AppUpdater.checkForUpdates(_:)), keyEquivalent: "")
        item.target = AppUpdater.shared
        return item
    }

    private func buildMainMenu() {
        let main = NSMenu()

        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About That Thing", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        appMenu.addItem(checkForUpdatesItem())
        appMenu.addItem(.separator())
        appMenu.addItem(menuItem("Settings…", #selector(openSettingsAction), key: ","))
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide That Thing", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        let hideOthers = appMenu.addItem(
            withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
        hideOthers.keyEquivalentModifierMask = [.command, .option]
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit That Thing", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        main.addItem(submenu(appMenu, title: "That Thing"))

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
    @objc private func openRecallAction() {
        if capture.isVisible { capture.hide(restoreApp: false) }
        recallPanel.toggle(target: captureTarget())
    }
    @objc private func openAskAction() {
        recallPanel.hide()
        app.tab = .ask
        showMain()
        app.focusAskTrigger += 1
    }
    @objc private func openMainAction() { showMain() }
    @objc private func openSettingsAction() { showSettings(nil) }
    @objc private func openFocusDiagnosticsAction() { showFocusDiagnostics() }
    @objc private func focusDoneAction() {
        Task { await client.logFocusAction("done", delta: 1) }
    }
    @objc private func focusPendingAction() {
        Task { await client.logFocusAction("pending") }
    }
    @objc private func focusPassAction() {
        Task { await client.grantFocusPass(scope: "day", durationMinutes: 120, reason: "Menu bar 2h pass") }
    }
    @objc private func focusTogglePauseAction() {
        let next = client.focusStatus?.mode == "paused" ? "active" : "paused"
        Task { await client.setFocusMode(next) }
    }
    @objc private func quitAction() { NSApp.terminate(nil) }
    @objc private func tabAsk() {
        app.tab = .ask
        showMain()
    }
    @objc private func tabBrain() {
        app.tab = .brain
        showMain()
    }
    @objc private func tabLibrary() {
        app.tab = .library
        showMain()
    }
    @objc private func refreshAction() { Task { await client.refreshAll() } }
}

final class MainWindow: NSWindow {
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
