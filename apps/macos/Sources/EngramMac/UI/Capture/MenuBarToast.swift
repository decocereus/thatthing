import AppKit
import SwiftUI

/// The small confirmation under the menu bar glyph after a save: "● Saved to Spring Film 143".
@MainActor
final class MenuBarToast {
    private var panel: NSPanel?
    private var hideTask: Task<Void, Never>?
    private let state = ToastState()

    final class ToastState: ObservableObject {
        @Published var shown = false
        @Published var prefix = ""
        @Published var name: String?
        @Published var count: Int?
        @Published var tint: Color = Palette.text3
    }

    func show(prefix: String, name: String?, count: Int?, tint: Color, below anchor: NSRect?) {
        let panel = self.panel ?? make()
        self.panel = panel
        state.prefix = prefix
        state.name = name
        state.count = count.map { max(0, $0 - 1) }
        state.tint = tint
        let size = NSSize(width: 340, height: 60)
        let screen = NSScreen.screens.first { anchor.map($0.frame.intersects) ?? false } ?? NSScreen.main
        let visible = screen?.visibleFrame ?? .zero
        let right = anchor.map { min(visible.maxX - 8, $0.maxX + 12) } ?? visible.maxX - 8
        panel.setFrame(
            NSRect(x: right - size.width, y: visible.maxY - size.height - 2, width: size.width, height: size.height), display: false)
        panel.orderFrontRegardless()
        state.shown = true
        // The count rolls up by one shortly after the toast lands.
        Task {
            try? await Task.sleep(for: .milliseconds(260))
            if let count { withAnimation(.timingCurve(0.19, 1, 0.22, 1, duration: 0.22)) { state.count = count } }
        }
        hideTask?.cancel()
        hideTask = Task {
            try? await Task.sleep(for: .seconds(2.1))
            guard !Task.isCancelled else { return }
            state.shown = false
            try? await Task.sleep(for: .milliseconds(250))
            guard !Task.isCancelled else { return }
            panel.orderOut(nil)
        }
    }

    private func make() -> NSPanel {
        let panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.level = .statusBar
        panel.backgroundColor = .clear
        panel.isOpaque = false
        panel.hasShadow = false
        panel.ignoresMouseEvents = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.contentView = NSHostingView(rootView: ToastBody(state: state))
        return panel
    }

    private struct ToastBody: View {
        @ObservedObject var state: ToastState
        var body: some View {
            HStack(spacing: 7) {
                Dot(color: state.tint)
                HStack(spacing: 4) {
                    Text(state.prefix).foregroundStyle(Palette.text2)
                    if let name = state.name { Text(name).foregroundStyle(Palette.text).fontWeight(.medium) }
                    if let count = state.count {
                        Text("\(count)")
                            .foregroundStyle(Palette.text3)
                            .monospacedDigit()
                            .contentTransition(.numericText(value: Double(count)))
                            .padding(.leading, 2)
                    }
                }
                .font(Typeface.geist(12))
            }
            .padding(.horizontal, 11)
            .padding(.vertical, 8)
            .raisedSurface(radius: Radius.control)
            .opacity(state.shown ? 1 : 0)
            .scaleEffect(state.shown || Motion.reduceMotion ? 1 : 0.96, anchor: .topTrailing)
            .offset(y: state.shown || Motion.reduceMotion ? 0 : -4)
            .animation(.timingCurve(0.19, 1, 0.22, 1, duration: 0.2), value: state.shown)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topTrailing)
            .padding(.top, 6)
            .padding(.trailing, 4)
        }
    }
}
