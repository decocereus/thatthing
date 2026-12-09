import AppKit
import SwiftUI

enum ShellMetrics {
    /// The title bar strip (.bar): traffic lights, the tabs, sync status and settings.
    static let barHeight: CGFloat = 42
}

/// The main window's root: a 42pt bar with centred pill tabs over the current tab.
struct MainShell: View {
    @ObservedObject var app: AppModel
    let client: DaemonClient

    var body: some View {
        VStack(spacing: 0) {
            TitleBar(app: app, client: client)
            ZStack {
                switch app.tab {
                case .ask: AskView(app: app, client: client)
                case .brain: BrainView(app: app, client: client)
                case .library: LibraryView(app: app, client: client)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(Palette.ground)
        .overlay(alignment: .top) {
            if let toast = app.toast {
                ToastPill(toast: toast)
                    .padding(.top, ShellMetrics.barHeight + 12)
                    .transition(.opacity.combined(with: .offset(y: -4)))
            }
        }
        .background(KeyboardShortcuts(app: app))
    }
}

private struct TitleBar: View {
    @ObservedObject var app: AppModel
    let client: DaemonClient

    var body: some View {
        ZStack {
            BarDragArea()
            HStack(spacing: 12) {
                Spacer()
                SyncBadge(client: client)
                Button {
                    app.openSettings(nil)
                } label: {
                    IconView(.settings, size: 16).foregroundStyle(Palette.text2)
                        .frame(width: 26, height: 26)
                }
                .buttonStyle(PlainPressStyle())
                .help("Settings (⌘,)")
            }
            .padding(.horizontal, 14)
            PillSegments(items: MainTab.allCases, selection: $app.tab, title: \.title)
        }
        .frame(height: ShellMetrics.barHeight)
        .hairline(.bottom)
    }
}

/// "● Synced" in the title bar.
struct SyncBadge: View {
    @ObservedObject var client: DaemonClient

    var body: some View {
        let (label, color) = state
        HStack(spacing: 6) {
            Dot(color: color)
            Text(label).textStyle(.secondary, Palette.text2)
        }
        .help(client.status?.sync.serverURL ?? "Everything stays on this Mac until you set up sync.")
    }

    private var state: (String, Color) {
        guard client.isConnected, let status = client.status else { return ("Offline", Palette.text3) }
        let sync = status.sync
        guard sync.enabled else { return ("On this Mac", Palette.text3) }
        if !sync.conflicts.isEmpty { return ("Needs a look", Palette.areas[4]) }
        if sync.pendingChanges > 0 { return ("Syncing", Palette.accent) }
        return ("Synced", Palette.ok)
    }
}

struct ToastPill: View {
    let toast: AppToast
    var body: some View {
        HStack(spacing: 7) {
            if let dot = toast.dot { Dot(color: dot) }
            Text(toast.message).textStyle(.secondary, Palette.text)
        }
        .padding(.horizontal, 11)
        .padding(.vertical, 8)
        .raisedSurface(radius: Radius.control)
    }
}

/// Lets the empty parts of the bar drag the window, like a normal title bar.
struct BarDragArea: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView { DragView() }
    func updateNSView(_ nsView: NSView, context: Context) {}

    private final class DragView: NSView {
        override var mouseDownCanMoveWindow: Bool { true }
        override func mouseDown(with event: NSEvent) {
            if event.clickCount == 2 {
                window?.performZoom(nil)
            } else {
                window?.performDrag(with: event)
            }
        }
    }
}

/// ⌘1–⌘3 switch tabs. Hidden buttons so the shortcuts work whatever has focus.
private struct KeyboardShortcuts: View {
    @ObservedObject var app: AppModel
    var body: some View {
        ZStack {
            Button("") {
                app.tab = .ask
                app.focusAskTrigger += 1
            }.keyboardShortcut("1", modifiers: .command)
            Button("") { app.tab = .brain }.keyboardShortcut("2", modifiers: .command)
            Button("") { app.tab = .library }.keyboardShortcut("3", modifiers: .command)
            Button("") {
                app.tab = .ask
                app.focusAskTrigger += 1
            }.keyboardShortcut("k", modifiers: .command)
        }
        .opacity(0)
        .frame(width: 0, height: 0)
        .accessibilityHidden(true)
    }
}
