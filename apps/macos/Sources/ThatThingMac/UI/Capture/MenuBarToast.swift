import AppKit
import SwiftUI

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
        @Published var notice: String?
    }

    func show(prefix: String, name: String?, count: Int?, tint: Color, below anchor: NSRect?) {
        state.prefix = prefix
        state.name = name
        state.count = count.map { max(0, $0 - 1) }
        state.tint = tint
        state.notice = nil
        present(size: NSSize(width: 340, height: 60), below: anchor, for: .seconds(2.1))
        Task {
            try? await Task.sleep(for: .milliseconds(260))
            if let count { withAnimation(.timingCurve(0.19, 1, 0.22, 1, duration: 0.22)) { state.count = count } }
        }
    }

    /// A longer explanation, such as which permission to allow and where. Stays up long enough to read.
    func notice(_ text: String, below anchor: NSRect?) {
        state.prefix = ""
        state.name = nil
        state.count = nil
        state.tint = Palette.sun
        state.notice = text
        present(size: NSSize(width: 360, height: 96), below: anchor, for: .seconds(7))
    }

    private func present(size: NSSize, below anchor: NSRect?, for duration: Duration) {
        let panel = self.panel ?? make()
        self.panel = panel
        let screen = NSScreen.screens.first { anchor.map($0.frame.intersects) ?? false } ?? NSScreen.main
        let visible = screen?.visibleFrame ?? .zero
        let right = anchor.map { min(visible.maxX - 8, $0.maxX + 12) } ?? visible.maxX - 8
        panel.setFrame(
            NSRect(x: right - size.width, y: visible.maxY - size.height - 2, width: size.width, height: size.height), display: false)
        panel.orderFrontRegardless()
        state.shown = true
        hideTask?.cancel()
        hideTask = Task {
            try? await Task.sleep(for: duration)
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

    struct ToastBody: View {
        @ObservedObject var state: ToastState
        var body: some View {
            HStack(alignment: state.notice == nil ? .center : .firstTextBaseline, spacing: 7) {
                Dot(color: state.tint)
                if let notice = state.notice {
                    Text(notice)
                        .font(Typeface.geist(12))
                        .foregroundStyle(Palette.text)
                        .lineSpacing(2)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: 300, alignment: .leading)
                } else {
                    message
                }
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

        private var message: some View {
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
    }
}
