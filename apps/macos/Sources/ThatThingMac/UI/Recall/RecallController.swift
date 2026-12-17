import AppKit
import SwiftUI

@MainActor
final class RecallController {
    let app: AppModel
    private var panel: CapturePanel?
    private var model: RecallModel?
    private var extraction: Task<Void, Never>?
    private var localMonitor: Any?
    private var outsideMonitor: Any?
    private var activationObserver: NSObjectProtocol?

    init(app: AppModel) { self.app = app }

    func toggle(target: NSRunningApplication?) {
        if panel != nil {
            hide()
            return
        }
        show(ContextGrabber.capture(targetApp: target))
    }

    func show(_ context: GrabbedContext) {
        hide()
        let model = RecallModel(client: app.client, context: context)
        self.model = model
        let panel = CapturePanel(
            contentRect: NSRect(x: 0, y: 0, width: 472, height: 240),
            styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        self.panel = panel
        panel.isFloatingPanel = true
        panel.level = .floating
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.hidesOnDeactivate = false
        panel.becomesKeyOnlyIfNeeded = true
        panel.isReleasedWhenClosed = false
        panel.backgroundColor = .clear
        panel.isOpaque = false
        panel.hasShadow = true
        panel.isMovableByWindowBackground = true
        panel.animationBehavior = .none
        let mouse = NSEvent.mouseLocation
        let screen = NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main
        let bounds = screen?.visibleFrame.insetBy(dx: 14, dy: 14) ?? NSRect(x: 0, y: 0, width: 900, height: 700)
        let anchor = Self.position(mouse: mouse, bounds: bounds)
        let root = RecallView(
            app: app, model: model, agent: model.agent,
            close: { [weak self] in self?.hide() },
            focus: { [weak panel] in if !DevSpace.isOn { panel?.makeKey() } },
            resized: { [weak panel] height in
                guard let panel else { return }
                let top = panel.isVisible ? panel.frame.maxY : anchor.y
                let x = panel.isVisible ? panel.frame.minX : anchor.x
                panel.setFrame(NSRect(x: x, y: max(bounds.minY, top - height), width: 472, height: height), display: true)
            })
        let host = NSHostingView(rootView: root)
        host.sizingOptions = []
        panel.contentView = host
        panel.setFrameTopLeftPoint(anchor)
        model.start()
        if !model.hasSelection, let url = model.url, let bundle = context.targetBundleID, let pid = context.targetPID {
            model.resolving = true
            extraction = Task { [weak self] in
                let selection = await PageExtractor.browserSelection(pid: pid, bundleID: bundle, url: url)
                guard !Task.isCancelled, let self, self.model === model else { return }
                model.resolving = false
                guard NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else {
                    self.hide()
                    return
                }
                if let selection, !model.hasSelection {
                    model.selection = selection
                    model.refreshMatches()
                }
            }
        }
        DevSpace.show(panel, key: false)
        if DevSpace.isOn {
            Diagnostics.log("recall_shown", fields: ["nonactivating": panel.styleMask.contains(.nonactivatingPanel) ? "1" : "0"])
        } else {
            installDismissal()
        }
    }

    static func position(mouse: NSPoint, bounds: NSRect) -> NSPoint {
        let x = mouse.x + 490 <= bounds.maxX ? mouse.x + 16 : mouse.x - 488
        return NSPoint(
            x: max(bounds.minX, min(x, bounds.maxX - 472)),
            y: min(bounds.maxY, max(bounds.minY + 410, mouse.y + 28)))
    }

    private func installDismissal() {
        let events: NSEvent.EventTypeMask = [.leftMouseDown, .rightMouseDown, .otherMouseDown, .keyDown]
        outsideMonitor = NSEvent.addGlobalMonitorForEvents(matching: events) { [weak self] event in
            if event.type != .keyDown || event.keyCode == 53 { self?.hide() }
        }
        localMonitor = NSEvent.addLocalMonitorForEvents(matching: events) { [weak self] event in
            guard let self else { return event }
            if event.type == .keyDown {
                if event.keyCode == 53 {
                    self.hide()
                    return nil
                }
            } else if event.window !== self.panel, !(event.window is NSPanel) {
                self.hide()
            }
            return event
        }
        activationObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] _ in Task { @MainActor in self?.hide() } }
    }

    func hide() {
        extraction?.cancel()
        extraction = nil
        model?.stop()
        model = nil
        if let localMonitor { NSEvent.removeMonitor(localMonitor) }
        if let outsideMonitor { NSEvent.removeMonitor(outsideMonitor) }
        if let activationObserver { NSWorkspace.shared.notificationCenter.removeObserver(activationObserver) }
        localMonitor = nil
        outsideMonitor = nil
        activationObserver = nil
        panel?.orderOut(nil)
        panel = nil
    }
}
