import AppKit
import Carbon.HIToolbox
import Combine
import SwiftUI

/// A borderless panel that takes keyboard focus without activating Engram,
/// so the app you were in stays frontmost behind it.
final class CaptureFloatingPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

@MainActor
final class FloatingCaptureController {
    private let client: DaemonClient
    private var panel: CaptureFloatingPanel?
    private var hostingView: NSHostingView<HUDRootView>?
    private var model: HUDModel?
    private var keyMonitor: Any?
    private var resignObserver: NSObjectProtocol?
    private var sizeSubscription: AnyCancellable?
    /// True while the panel is hidden on purpose, for an interactive screenshot.
    private var isSuspended = false
    /// Set when Engram had to activate itself to take keyboard focus; reactivated on dismiss.
    private var appToRestore: NSRunningApplication?

    /// Called with a capture id when the user asks to open it in the main window.
    var onOpenInApp: (String) -> Void = { _ in }

    init(client: DaemonClient) {
        self.client = client
    }

    var isVisible: Bool {
        panel?.isVisible == true
    }

    /// Hotkey behavior: open in `mode`, switch to it if the other mode is showing, or close if it already is.
    func toggle(mode: HUDMode, targetApp: NSRunningApplication?) {
        if isVisible, let model {
            if model.mode == mode {
                dismiss()
            } else {
                model.setMode(mode)
            }
            return
        }
        present(mode: mode, targetApp: targetApp)
    }

    /// Opens the HUD with context grabbed from `targetApp`. The grab runs before the panel takes focus.
    func present(mode: HUDMode, targetApp: NSRunningApplication?) {
        present(mode: mode, context: ContextGrabber.capture(targetApp: targetApp))
    }

    /// Opens the HUD in Capture mode with a context built elsewhere, such as a drop.
    func present(mode: HUDMode, context: GrabbedContext) {
        tearDownSession()

        let model = HUDModel(client: client, context: context, mode: mode)
        model.onDismiss = { [weak self] in self?.dismiss() }
        model.onOpenInApp = { [weak self] id in self?.onOpenInApp(id) }
        model.onRequestScreenshot = { [weak self] in self?.captureScreenshot() }
        self.model = model

        let panel = self.panel ?? makePanel()
        self.panel = panel
        let root = HUDRootView(model: model)
        if let hostingView {
            hostingView.rootView = root
        } else {
            installHostingView(root, in: panel)
        }

        panel.setFrame(frame(for: model.targetSize, on: activeScreen()), display: false)
        panel.alphaValue = 0
        panel.orderFrontRegardless()
        panel.makeKey()

        // The capture view reports its measured height on the first layout pass.
        // Resize to it before fading in, then animate later changes.
        DispatchQueue.main.async { [weak self, weak model] in
            guard let self, let model, self.model === model else { return }
            self.resize(to: model.targetSize, animated: false)
            NSAnimationContext.runAnimationGroup { context in
                context.duration = 0.12
                panel.animator().alphaValue = 1
            }
            self.sizeSubscription = model.$mode
                .combineLatest(model.$captureBodyHeight)
                .receive(on: RunLoop.main)
                .sink { [weak self, weak model] _, _ in
                    guard let self, let model else { return }
                    self.resize(to: model.targetSize, animated: true)
                }
        }

        installMonitors(for: panel)
        ensureKeyFocus(for: panel)
    }

    /// A non-activating panel normally takes keyboard focus while the other app stays frontmost.
    /// If the window server declines, activate Engram so typing still lands in the HUD.
    private func ensureKeyFocus(for panel: CaptureFloatingPanel) {
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.08) { [weak self] in
            guard let self, self.model != nil, panel.isVisible, !panel.isKeyWindow else { return }
            let front = NSWorkspace.shared.frontmostApplication
            if front?.processIdentifier != ProcessInfo.processInfo.processIdentifier {
                self.appToRestore = front
            }
            NSApp.activate(ignoringOtherApps: true)
            panel.makeKeyAndOrderFront(nil)
        }
    }

    func dismiss() {
        guard let panel else { return }
        tearDownSession()
        if let app = appToRestore {
            appToRestore = nil
            app.activate()
        }
        NSAnimationContext.runAnimationGroup({ context in
            context.duration = 0.1
            panel.animator().alphaValue = 0
        }, completionHandler: { [weak self] in
            Task { @MainActor in
                // A new session may have started during the fade.
                if self?.model == nil { panel.orderOut(nil) }
            }
        })
    }

    private func tearDownSession() {
        sizeSubscription = nil
        if let keyMonitor {
            NSEvent.removeMonitor(keyMonitor)
        }
        keyMonitor = nil
        if let resignObserver {
            NotificationCenter.default.removeObserver(resignObserver)
        }
        resignObserver = nil
        isSuspended = false
        model?.cancelBackgroundWork()
        model = nil
    }

    // MARK: - Panel

    private func makePanel() -> CaptureFloatingPanel {
        let panel = CaptureFloatingPanel(
            contentRect: NSRect(origin: .zero, size: HUDMetrics.recallSize),
            styleMask: [.borderless, .nonactivatingPanel, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        panel.isFloatingPanel = true
        panel.level = .floating
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.isMovableByWindowBackground = true
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.backgroundColor = .clear
        panel.isOpaque = false
        panel.hasShadow = true
        panel.animationBehavior = .none
        return panel
    }

    /// The glass is an `NSVisualEffectView` masked to a rounded rect, so the blur samples
    /// the desktop behind the panel and the window shadow follows the rounded shape.
    private func installHostingView(_ root: HUDRootView, in panel: CaptureFloatingPanel) {
        let glass = NSVisualEffectView()
        glass.material = .hudWindow
        glass.blendingMode = .behindWindow
        glass.state = .active
        glass.maskImage = Self.roundedMask(radius: Theme.Radius.hud)

        let hosting = NSHostingView(rootView: root)
        hosting.sizingOptions = []
        hosting.translatesAutoresizingMaskIntoConstraints = false
        glass.addSubview(hosting)
        NSLayoutConstraint.activate([
            hosting.leadingAnchor.constraint(equalTo: glass.leadingAnchor),
            hosting.trailingAnchor.constraint(equalTo: glass.trailingAnchor),
            hosting.topAnchor.constraint(equalTo: glass.topAnchor),
            hosting.bottomAnchor.constraint(equalTo: glass.bottomAnchor),
        ])
        panel.contentView = glass
        hostingView = hosting
    }

    private static func roundedMask(radius: CGFloat) -> NSImage {
        let edge = radius * 2 + 1
        let image = NSImage(size: NSSize(width: edge, height: edge), flipped: false) { rect in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).fill()
            return true
        }
        image.capInsets = NSEdgeInsets(top: radius, left: radius, bottom: radius, right: radius)
        image.resizingMode = .stretch
        return image
    }

    private func activeScreen() -> NSScreen? {
        let mouse = NSEvent.mouseLocation
        return NSScreen.screens.first { NSMouseInRect(mouse, $0.frame, false) } ?? NSScreen.main
    }

    /// Centered horizontally, with the top edge a fifth of the way down the screen.
    private func frame(for size: CGSize, on screen: NSScreen?) -> NSRect {
        let visible = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let top = visible.maxY - visible.height * 0.2
        return NSRect(
            x: (visible.midX - size.width / 2).rounded(),
            y: (top - size.height).rounded(),
            width: size.width,
            height: size.height
        )
    }

    /// Resizes around the top center, so the panel grows downward and sideways evenly.
    private func resize(to size: CGSize, animated: Bool) {
        guard let panel else { return }
        let current = panel.frame
        guard abs(current.width - size.width) > 0.5 || abs(current.height - size.height) > 0.5 else { return }
        let target = NSRect(
            x: (current.midX - size.width / 2).rounded(),
            y: (current.maxY - size.height).rounded(),
            width: size.width,
            height: size.height
        )
        guard animated, panel.isVisible else {
            panel.setFrame(target, display: true)
            return
        }
        NSAnimationContext.runAnimationGroup { context in
            context.duration = 0.2
            context.timingFunction = CAMediaTimingFunction(controlPoints: 0.2, 0.9, 0.3, 1)
            panel.animator().setFrame(target, display: true)
        }
    }

    // MARK: - Keyboard and focus

    private func installMonitors(for panel: CaptureFloatingPanel) {
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, event.window === self.panel, let model = self.model else { return event }
            return self.handleKey(event, model: model) ? nil : event
        }
        resignObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.didResignKeyNotification, object: panel, queue: .main
        ) { [weak self] _ in
            Task { @MainActor in
                guard let self, !self.isSuspended, self.model?.isSaving != true else { return }
                self.dismiss()
            }
        }
    }

    /// Keys are handled here, ahead of the focused text field, so they work wherever focus is.
    private func handleKey(_ event: NSEvent, model: HUDModel) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
        let editor = panel?.firstResponder as? NSTextView
        if editor?.hasMarkedText() == true { return false }

        switch Int(event.keyCode) {
        case kVK_Escape:
            dismiss()
            return true
        case kVK_Tab where flags.isEmpty || flags == .shift:
            model.toggleMode()
            return true
        case kVK_Return, kVK_ANSI_KeypadEnter:
            // ⌥↩ and ⇧↩ stay with the text field for line breaks.
            guard flags.isEmpty || flags == .command else { return false }
            model.primaryAction()
            return true
        case kVK_DownArrow where model.mode == .recall && flags.isEmpty:
            model.moveSelection(by: 1)
            return true
        case kVK_UpArrow where model.mode == .recall && flags.isEmpty:
            model.moveSelection(by: -1)
            return true
        case kVK_ANSI_C where model.mode == .recall && flags == .command:
            // Leave ⌘C alone when the user has selected text in the search field.
            if let editor, editor.selectedRange().length > 0 { return false }
            model.copySelected()
            return true
        case kVK_ANSI_O where model.mode == .recall && flags == .command:
            model.openSelectedInApp()
            return true
        default:
            return false
        }
    }

    // MARK: - Screenshot

    /// Hides the HUD, runs the system's interactive region capture, and attaches the result.
    private func captureScreenshot() {
        guard let panel, model != nil else { return }
        isSuspended = true
        panel.orderOut(nil)

        let file = FileManager.default.temporaryDirectory
            .appendingPathComponent("engram-capture-\(UUID().uuidString).png")
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        process.arguments = ["-i", "-x", file.path]
        process.terminationHandler = { [weak self] _ in
            let data = try? Data(contentsOf: file)
            try? FileManager.default.removeItem(at: file)
            Task { @MainActor in self?.finishScreenshot(data) }
        }
        do {
            try process.run()
        } catch {
            finishScreenshot(nil)
        }
    }

    private func finishScreenshot(_ png: Data?) {
        guard let panel, let model else { return }
        if let png {
            model.attachImage(png, sourceApp: "Screenshot")
        }
        panel.orderFrontRegardless()
        panel.makeKey()
        isSuspended = false
    }
}

// MARK: - Root view

struct HUDRootView: View {
    @ObservedObject var model: HUDModel

    var body: some View {
        VStack(spacing: 0) {
            HUDHeader(model: model)
                .frame(height: HUDMetrics.headerHeight)
            ZStack(alignment: .top) {
                switch model.mode {
                case .capture:
                    HUDCaptureView(model: model).transition(.opacity)
                case .recall:
                    HUDRecallView(model: model).transition(.opacity)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .opacity(model.toast == nil ? 1 : 0.3)
        .overlay {
            if let toast = model.toast {
                ToastView(
                    message: toast.message,
                    symbol: toast.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill",
                    tint: toast.isError ? Theme.danger : Theme.success
                )
                .transition(.scale(scale: 0.85).combined(with: .opacity))
            }
        }
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.hud)
                .strokeBorder(
                    LinearGradient(
                        colors: [.white.opacity(0.28), .white.opacity(0.08)],
                        startPoint: .top, endPoint: .bottom
                    ),
                    lineWidth: 1
                )
                .allowsHitTesting(false)
        }
        .tint(Theme.accent)
        .animation(.easeOut(duration: 0.16), value: model.mode)
    }
}

/// The mode switcher and the badge that says where the capture came from.
private struct HUDHeader: View {
    @ObservedObject var model: HUDModel
    @Namespace private var switcher

    var body: some View {
        HStack(spacing: 10) {
            HStack(spacing: 2) {
                ForEach(HUDMode.allCases) { mode in
                    segment(mode)
                }
            }
            .padding(3)
            .background(Color.primary.opacity(0.07), in: Capsule())

            KeyCap("⇥")
                .help("Press Tab to switch between Capture and Recall")

            Spacer(minLength: 12)

            if model.mode == .capture {
                Label(model.sourceBadge, systemImage: model.sourceBadgeSymbol)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .padding(.horizontal, 9)
                    .frame(height: 22)
                    .background(Color.primary.opacity(0.07), in: Capsule())
                    .transition(.opacity)
            } else if let count = model.client.status?.captureCount {
                Text("\(count.formatted()) captures")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.tertiary)
                    .transition(.opacity)
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 4)
    }

    private func segment(_ mode: HUDMode) -> some View {
        let isOn = model.mode == mode
        return Button {
            model.setMode(mode)
        } label: {
            HStack(spacing: 5) {
                Image(systemName: mode.symbol).font(.system(size: 10.5, weight: .semibold))
                Text(mode.title).font(.system(size: 12, weight: .semibold))
                Text(mode.shortcut)
                    .font(.system(size: 10, weight: .medium, design: .rounded))
                    .opacity(0.5)
            }
            .foregroundStyle(isOn ? Color.primary : Color.secondary)
            .padding(.horizontal, 10)
            .frame(height: 24)
            .background {
                if isOn {
                    Capsule()
                        .fill(Color.primary.opacity(0.13))
                        .matchedGeometryEffect(id: "segment", in: switcher)
                }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .animation(.spring(response: 0.28, dampingFraction: 0.82), value: model.mode)
    }
}
