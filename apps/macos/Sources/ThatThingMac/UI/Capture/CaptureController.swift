import AppKit
import Carbon.HIToolbox
import SwiftUI

final class CapturePanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

@MainActor
final class CaptureController {
    private let app: AppModel
    private var client: DaemonClient { app.client }
    let model: CaptureModel
    private let presentation = CapturePresentation()
    private var panel: CapturePanel?
    private var keyMonitor: Any?
    private var resignObserver: NSObjectProtocol?
    private var appToRestore: NSRunningApplication?
    private var isSuspended = false
    private var saveGeneration = 0
    private var pendingAccessibilityPrompt = false
    private let permissions = PermissionPrompts()

    var confirm: (_ message: String, _ area: String?, _ count: Int?, _ tint: Color) -> Void = { _, _, _, _ in }
    /// Shows a longer one-time explanation under the menu bar icon, such as a missing permission.
    var notify: (_ text: String) -> Void = { _ in }

    init(app: AppModel) {
        self.app = app
        model = CaptureModel(client: app.client)
    }

    var isVisible: Bool { panel?.isVisible == true && presentation.shown }

    func toggle(targetApp: NSRunningApplication?) {
        if isVisible {
            hide()
        } else {
            let context: GrabbedContext? =
                CaptureSettings.attachContext
                ? targetApp.map { ContextGrabber.capture(targetApp: $0) }
                : nil
            show(context: context)
        }
    }

    func show(context: GrabbedContext?) {
        if isVisible, let panel {
            if !DevSpace.isOn {
                panel.orderFrontRegardless()
                panel.makeKey()
            }
            return
        }
        let hadDraft = model.prepareForOpen(with: context)
        let panel = self.panel ?? makePanel()
        self.panel = panel
        panel.setFrame(frame(on: activeScreen()), display: false)
        if DevSpace.isOn {
            DevSpace.show(panel)
        } else {
            panel.orderFrontRegardless()
            panel.makeKey()
        }
        presentation.wipe = false
        presentation.fadeAttachments = false
        presentation.fly = nil
        presentation.shown = true
        if hadDraft { model.reopenedWithDraft() } else { model.refile() }
        installMonitors(for: panel)
        ensureKeyFocus(panel)
        checkPermissionsOnOpen()
    }

    /// Accessibility is asked for once, after this panel closes, because the system prompt takes
    /// focus and would dismiss the panel. A browser that refused Automation is explained once.
    private func checkPermissionsOnOpen() {
        guard !DevSpace.isOn else { return }
        if permissions.claimAccessibilityPrompt(trusted: AXIsProcessTrusted(), attachContext: CaptureSettings.attachContext) {
            pendingAccessibilityPrompt = true
        }
        if let denial = permissions.claimAutomationNotice() {
            notify(denial.notice)
        }
    }

    func hide(restoreApp: Bool = true) {
        guard let panel, presentation.shown else { return }
        presentation.shown = false
        removeMonitors()
        if restoreApp, let app = appToRestore {
            appToRestore = nil
            app.activate()
        } else {
            appToRestore = nil
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { [weak self] in
            guard let self, !self.presentation.shown else { return }
            panel.orderOut(nil)
            if self.pendingAccessibilityPrompt {
                self.pendingAccessibilityPrompt = false
                ContextGrabber.requestAccessibilityPermission()
            }
            if case .ask = self.model.view {
                self.model.clearDraft()
            } else if !self.model.hasUserDraft {
                self.model.clearDraft()
            }
        }
    }

    func save(ask: Bool) {
        guard model.view == .compose, !model.isSaving else { return }
        guard model.hasContent else {
            presentation.nopeStart = Date()
            return
        }
        let reduce = Motion.reduceMotion
        saveGeneration += 1
        let generation = saveGeneration
        model.isSaving = true
        model.error = nil
        let guess = model.guessSpace()
        let tint = Palette.area(guess)
        if let guess { model.fileLabel = .saved(slug: guess) }

        let pendingOCR = model.detachOCRTask()
        let request = Task { try await client.submitCapture(model.payload()) }

        let from = flyOrigin()
        let to = CGPoint(x: 16 + CaptureMetrics.markSize / 2, y: 14 + CaptureMetrics.markSize / 2)
        let duration = 0.3 + min(0.18, abs(from.x - to.x) * 0.5 / 1000)
        presentation.wipe = !model.text.isEmpty
        presentation.fadeAttachments = true
        if !reduce {
            presentation.fly = FlyingDot(start: Date(), from: from, to: to, duration: duration, color: tint)
        }

        Task {
            try? await Task.sleep(for: .seconds(reduce ? 0 : duration))
            presentation.fly = nil
            model.mark.gulp(tint: tint)
            try? await Task.sleep(for: .milliseconds(reduce ? 0 : 260))
            do {
                let saved = try await request.value
                if let pendingOCR {
                    client.attachOCRText(toCapture: saved.frontmatter.id, from: pendingOCR)
                }
                guard saveGeneration == generation else { return }
                let slug = saved.frontmatter.space
                if ask {
                    presentation.wipe = false
                    presentation.fadeAttachments = false
                    model.enterAskView(spaceSlug: slug, captureID: saved.frontmatter.id)
                } else {
                    model.clearDraft()
                    hide()
                    let count = client.status?.spaceCounts.first { $0.slug == slug }?.count
                    confirm(slug == "inbox" ? "Saved" : "Saved to", slug == "inbox" ? nil : app.spaceName(slug), count, Palette.area(slug))
                }
            } catch {
                pendingOCR?.cancel()
                guard saveGeneration == generation else { return }
                model.isSaving = false
                model.error = "Couldn't save. \(error.localizedDescription)"
                model.fileLabel = .unknown
                presentation.wipe = false
                presentation.fadeAttachments = false
            }
        }
    }

    private func flyOrigin() -> CGPoint {
        let fieldWidth = CaptureMetrics.width - CaptureMetrics.textInset - 16
        if !model.text.isEmpty {
            let line = String(model.text.split(separator: "\n").first ?? "")
            let font = Typeface.geistNS(17, weight: 500)
            let w = (line as NSString).size(withAttributes: [.font: font, .kern: -0.34]).width
            return CGPoint(x: CaptureMetrics.textInset + min(fieldWidth, w) + 2, y: 14 + 3 + 12)
        }
        return CGPoint(x: CaptureMetrics.textInset + 22, y: 14 + 30 + 13 + 22)
    }

    func choose(_ target: HandoffTarget) {
        guard case .ask(_, let id) = model.view, model.handoffChoice == nil else { return }
        model.handoffChoice = target
        Task {
            do {
                let result = try await client.handoff(
                    captureIDs: [id], instruction: "Pick up this thought I just saved in That Thing and help me take it further.",
                    harness: target.rawValue)
                if result.launched {
                    model.handoffResult = "Thread started in \(target.name)"
                    if let raw = result.threadURL, let url = URL(string: raw) { NSWorkspace.shared.open(url) }
                } else if let command = result.launchCommand {
                    Clipboard.copy(command)
                    model.handoffResult =
                        TerminalLauncher.launch(command: command)
                        ? "Opened in Terminal (command also copied)"
                        : "Command copied for \(target.name)"
                }
                try? await Task.sleep(for: .seconds(1))
                hide()
                confirm("Handed to", target.name, nil, Palette.accent)
            } catch {
                model.handoffChoice = nil
                model.handoffResult = nil
                model.error = error.localizedDescription
                model.handoffResult = "Couldn't reach \(target.name)"
            }
        }
    }

    private func makePanel() -> CapturePanel {
        let panel = CapturePanel(
            contentRect: NSRect(x: 0, y: 0, width: 560, height: 420),
            styleMask: [.borderless, .nonactivatingPanel, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        panel.isFloatingPanel = true
        panel.level = .floating
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.backgroundColor = .clear
        panel.isOpaque = false
        panel.hasShadow = false
        panel.animationBehavior = .none
        panel.isMovableByWindowBackground = true

        let root = CaptureView(
            model: model, presentation: presentation, app: app,
            choose: { [weak self] in self?.choose($0) },
            notNow: { [weak self] in self?.hide() })
        let hosting = NSHostingView(rootView: root)
        hosting.sizingOptions = []
        panel.contentView = hosting
        return panel
    }

    private func activeScreen() -> NSScreen? {
        let mouse = NSEvent.mouseLocation
        return NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main
    }

    private func frame(on screen: NSScreen?) -> NSRect {
        let size = NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 440)
        guard let visible = screen?.visibleFrame else { return NSRect(origin: .zero, size: size) }
        let top = visible.maxY - visible.height * 0.2 + CaptureMetrics.margin
        return NSRect(x: visible.midX - size.width / 2, y: top - size.height, width: size.width, height: size.height)
    }

    private func ensureKeyFocus(_ panel: CapturePanel) {
        guard !DevSpace.isOn else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.08) { [weak self] in
            guard let self, self.presentation.shown, !panel.isKeyWindow else { return }
            let front = NSWorkspace.shared.frontmostApplication
            if front?.processIdentifier != ProcessInfo.processInfo.processIdentifier { self.appToRestore = front }
            NSApp.activate(ignoringOtherApps: true)
            panel.makeKeyAndOrderFront(nil)
        }
    }

    private func installMonitors(for panel: CapturePanel) {
        removeMonitors()
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, event.window === self.panel else { return event }
            return self.handleKey(event) ? nil : event
        }
        resignObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.didResignKeyNotification, object: panel, queue: .main
        ) { [weak self] _ in
            Task { @MainActor in
                guard let self, !self.isSuspended, !self.model.isSaving, self.model.handoffChoice == nil else { return }
                self.hide(restoreApp: false)
            }
        }
    }

    private func removeMonitors() {
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        keyMonitor = nil
        if let resignObserver { NotificationCenter.default.removeObserver(resignObserver) }
        resignObserver = nil
    }

    private func handleKey(_ event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
        let editor = panel?.firstResponder as? NSTextView
        if editor?.hasMarkedText() == true { return false }
        switch Int(event.keyCode) {
        case kVK_Escape:
            if !model.isSaving { hide() }
            return true
        case kVK_Return, kVK_ANSI_KeypadEnter:
            guard flags.isEmpty || flags == .command else { return false }
            if case .ask = model.view {
                choose(app.handoffTarget ?? .claudeCode)
                return true
            }
            save(ask: flags == .command)
            return true
        case kVK_ANSI_1, kVK_ANSI_2, kVK_ANSI_3, kVK_ANSI_4:
            guard case .ask = model.view, flags.isEmpty else { return false }
            let keys = [kVK_ANSI_1, kVK_ANSI_2, kVK_ANSI_3, kVK_ANSI_4]
            if let index = keys.firstIndex(of: Int(event.keyCode)), index < HandoffTarget.allCases.count {
                choose(HandoffTarget.allCases[index])
            }
            return true
        case kVK_Delete where flags.isEmpty && model.text.isEmpty:
            model.removeLastAttachment()
            return true
        case kVK_ANSI_V where flags == .command:
            // swiftlint:disable:next no_direct_pasteboard_in_ui
            if NSPasteboard.general.string(forType: .string) == nil, let png = ContextGrabber.clipboardImagePNG() {
                model.attachImage(png, source: "Pasted image")
                return true
            }
            return false
        case kVK_ANSI_S where flags == [.command, .shift]:
            takeScreenshot()
            return true
        default:
            return false
        }
    }

    private func takeScreenshot() {
        guard let panel else { return }
        isSuspended = true
        panel.orderOut(nil)
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("thatthing-capture-\(UUID().uuidString).png")
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        process.arguments = ["-i", "-x", file.path]
        // Without Screen Recording the picture holds only the desktop and this app. Ask once, still take it,
        // and explain afterwards so the note isn't in the shot.
        let explain = !DevSpace.isOn && permissions.claimScreenRecordingPrompt(granted: CGPreflightScreenCaptureAccess())
        if explain { CGRequestScreenCaptureAccess() }
        process.terminationHandler = { [weak self] _ in
            let data = try? Data(contentsOf: file)
            try? FileManager.default.removeItem(at: file)
            Task { @MainActor in
                guard let self else { return }
                if explain { self.notify(PermissionNotice.screenRecording) }
                if let data { self.model.attachImage(data, source: "Screenshot") }
                panel.orderFrontRegardless()
                panel.makeKey()
                self.isSuspended = false
            }
        }
        do { try process.run() } catch {
            isSuspended = false
            panel.orderFrontRegardless()
        }
    }
}
