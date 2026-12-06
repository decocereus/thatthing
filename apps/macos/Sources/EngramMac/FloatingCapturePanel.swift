import AppKit
import SwiftUI

final class CaptureFloatingPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

@MainActor
final class FloatingCaptureController {
    private var panel: CaptureFloatingPanel?
    private let client: DaemonClient

    init(client: DaemonClient) {
        self.client = client
    }

    func toggle(targetApp: NSRunningApplication? = nil) {
        if let panel, panel.isVisible {
            panel.orderOut(nil)
            return
        }
        show(targetApp: targetApp)
    }

    func show(targetApp: NSRunningApplication? = nil) {
        let grabbed = ContextGrabber.capture(targetApp: targetApp)

        let panel = self.panel ?? makePanel()
        self.panel = panel

        let rootView = FloatingCaptureView(
            client: client,
            initialContext: grabbed,
            onDismiss: { [weak panel] in
                panel?.orderOut(nil)
            }
        )
        panel.contentView = NSHostingView(rootView: rootView)

        if let screen = NSScreen.main {
            let w: CGFloat = 620
            let h: CGFloat = 215
            let x = screen.visibleFrame.midX - w / 2
            let y = screen.visibleFrame.maxY - h - 140
            panel.setFrame(NSRect(x: x, y: y, width: w, height: h), display: true)
        }

        NSApp.activate(ignoringOtherApps: true)
        panel.makeKeyAndOrderFront(nil)
    }

    private func makePanel() -> CaptureFloatingPanel {
        let panel = CaptureFloatingPanel(
            contentRect: NSRect(x: 0, y: 0, width: 620, height: 215),
            styleMask: [.nonactivatingPanel, .titled, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        panel.isFloatingPanel = true
        panel.level = .floating
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.titleVisibility = .hidden
        panel.titlebarAppearsTransparent = true
        panel.isMovableByWindowBackground = true
        panel.backgroundColor = .clear
        panel.hasShadow = true
        return panel
    }
}

struct FloatingCaptureView: View {
    @ObservedObject var client: DaemonClient
    let initialContext: GrabbedContext
    let onDismiss: () -> Void

    @State private var intentText: String = ""
    @State private var contentText: String = ""
    @State private var sourceURL: String = ""
    @State private var selectedSpace: String = "auto"
    @State private var isSaving: Bool = false
    @State private var savedBanner: String?
    @FocusState private var intentFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Image(systemName: "brain.head.profile")
                    .font(.title3)
                    .foregroundStyle(.tint)
                Text("Capture to Engram")
                    .font(.headline)
                Spacer()
                if !sourceURL.isEmpty {
                    Label(
                        "\(initialContext.sourceApp) • \(shortHost(sourceURL))",
                        systemImage: initialContext.fromClipboard ? "doc.on.clipboard" : "globe"
                    )
                        .font(.caption)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(.quaternary, in: Capsule())
                        .lineLimit(1)
                } else {
                    Text(initialContext.sourceApp)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            // Primary Intent Input (the core UX: "show me when I ask for editing inspiration")
            TextField("What do you want to remember this for? (e.g. show me when I ask for video editing inspo)", text: $intentText)
                .textFieldStyle(.plain)
                .font(.system(size: 16, weight: .medium))
                .padding(10)
                .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 8))
                .focused($intentFocused)
                .onSubmit { save() }

            // Auto-captured URL / snippet (editable)
            VStack(alignment: .leading, spacing: 4) {
                if let grabbedTitle = initialContext.title, !grabbedTitle.isEmpty {
                    Text(grabbedTitle)
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.primary.opacity(0.85))
                        .lineLimit(1)
                }
                TextField("URL or note snippet...", text: $contentText)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 6))
            .onSubmit { save() }

            HStack {
                Picker("Space", selection: $selectedSpace) {
                    Text("Auto (Jev)").tag("auto")
                    ForEach(client.status?.space_counts ?? []) { sp in
                        Text(sp.name).tag(sp.slug)
                    }
                }
                .labelsHidden()
                .frame(width: 150)

                if let banner = savedBanner {
                    Text(banner)
                        .font(.caption.bold())
                        .foregroundStyle(.green)
                        .transition(.opacity)
                }

                Spacer()

                Button("Esc") { onDismiss() }
                    .keyboardShortcut(.escape, modifiers: [])
                    .buttonStyle(.borderless)
                    .foregroundStyle(.secondary)

                Button(isSaving ? "Saving..." : "Save ↵") { save() }
                    .buttonStyle(.borderedProminent)
                    .disabled(isSaving || (intentText.isEmpty && contentText.isEmpty))
            }
        }
        .padding(16)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(.white.opacity(0.18), lineWidth: 1)
        )
        .onAppear {
            sourceURL = initialContext.url ?? ""
            contentText = initialContext.text
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) {
                intentFocused = true
            }
        }
    }

    private func save() {
        guard !isSaving else { return }
        isSaving = true
        let payload = CaptureRequestPayload(
            content: contentText.isEmpty ? intentText : contentText,
            intent: intentText,
            title: initialContext.title,
            source_url: sourceURL.isEmpty ? nil : sourceURL,
            space: selectedSpace == "auto" ? nil : selectedSpace,
            tags: []
        )
        Task {
            do {
                let saved = try await client.submitCapture(payload)
                savedBanner = "Saved → \(saved.frontmatter.space)"
                try? await Task.sleep(nanoseconds: 650_000_000)
                isSaving = false
                onDismiss()
            } catch {
                savedBanner = "Failed: \(error.localizedDescription)"
                isSaving = false
            }
        }
    }

    private func shortHost(_ raw: String) -> String {
        URL(string: raw)?.host ?? raw
    }
}
