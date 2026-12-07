import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// The Second Brain window: sidebar, capture stream, and reader.
/// Connect Agents and Sync & Vault replace the stream and reader when selected.
///
/// The columns are a plain `HStack` sized from the window's own bounds, so nothing here can
/// ask for more room than the window has. Every column starts with the same 40pt titlebar strip.
struct DashboardView: View {
    @ObservedObject var client: DaemonClient
    @ObservedObject var router: AppRouter

    @State private var showNewSpace = false
    @State private var isDropTargeted = false
    @AppStorage("dashboard.streamWidth") private var streamWidth: Double = 380

    var body: some View {
        GeometryReader { proxy in
            HStack(spacing: 0) {
                sidebar
                page(width: proxy.size.width - (router.sidebarVisible ? Theme.Metrics.sidebarWidth + 1 : 0))
            }
            .frame(width: proxy.size.width, height: proxy.size.height, alignment: .topLeading)
            .clipped()
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .ignoresSafeArea()
        .tint(Theme.accent)
        .animation(.easeInOut(duration: 0.2), value: router.sidebarVisible)
        .sheet(isPresented: $showNewSpace) {
            NewSpaceSheet(client: client) { slug in
                router.sidebar = .space(slug)
            }
        }
        .onDrop(of: DropCapture.acceptedTypes, isTargeted: $isDropTargeted) { providers in
            DropCapture.context(from: providers) { context in
                router.captureContext(context)
            }
        }
        .overlay {
            if isDropTargeted {
                DropOverlay()
                    .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.14), value: isDropTargeted)
        .task {
            await client.refreshAll()
        }
    }

    /// The sidebar keeps its full width and slides out under a shrinking clip, so its rows never reflow.
    private var sidebar: some View {
        HStack(spacing: 0) {
            SidebarView(client: client, router: router, showNewSpace: $showNewSpace)
                .frame(width: Theme.Metrics.sidebarWidth)
            Theme.hairline.frame(width: 1)
        }
        .frame(width: router.sidebarVisible ? Theme.Metrics.sidebarWidth + 1 : 0, alignment: .trailing)
        .clipped()
        .allowsHitTesting(router.sidebarVisible)
        .accessibilityHidden(!router.sidebarVisible)
    }

    @ViewBuilder
    private func page(width: CGFloat) -> some View {
        switch router.sidebar {
        case .agents:
            AgentsConnectView(client: client, router: router)
        case .sync:
            SyncSettingsView(client: client, router: router)
        default:
            library(width: width)
        }
    }

    private func library(width: CGFloat) -> some View {
        let range = Theme.Metrics.streamWidth
        // The reader always keeps its minimum, even at the smallest window size.
        let limit = max(range.lowerBound, Double(width - Theme.Metrics.readerMinWidth))
        let stream = min(max(streamWidth, range.lowerBound), min(range.upperBound, limit))
        return HStack(spacing: 0) {
            CaptureStreamView(client: client, router: router)
                .frame(width: stream)
            ColumnResizer(width: $streamWidth, current: stream, range: range.lowerBound...min(range.upperBound, limit))
            CaptureDetailView(client: client, router: router)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

/// A hairline divider with a wider invisible handle for dragging the stream column's width.
private struct ColumnResizer: View {
    @Binding var width: Double
    /// The width on screen, which can be narrower than the stored one in a small window.
    let current: Double
    let range: ClosedRange<Double>

    @State private var startWidth: Double?

    var body: some View {
        Theme.hairline
            .frame(width: 1)
            .overlay {
                Color.clear
                    .frame(width: 9)
                    .contentShape(Rectangle())
                    .onHover { inside in
                        if inside { NSCursor.resizeLeftRight.push() } else { NSCursor.pop() }
                    }
                    .gesture(
                        DragGesture(minimumDistance: 1, coordinateSpace: .global)
                            .onChanged { value in
                                let start = startWidth ?? current
                                startWidth = start
                                width = min(max(start + value.translation.width, range.lowerBound), range.upperBound)
                            }
                            .onEnded { _ in startWidth = nil }
                    )
            }
    }
}

private struct DropOverlay: View {
    var body: some View {
        ZStack {
            Color.black.opacity(0.18)
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.35), style: StrokeStyle(lineWidth: 1.5, dash: [6, 5]))
                .padding(10)
            VStack(spacing: 8) {
                Image(systemName: "tray.and.arrow.down")
                    .font(.system(size: 26, weight: .regular))
                    .foregroundStyle(.secondary)
                Text("Drop to capture")
                    .font(.system(size: 16, weight: .semibold))
                Text("A link, some text, or an image. You'll add the intent next.")
                    .font(.system(size: 12.5))
                    .foregroundStyle(.secondary)
            }
            .padding(24)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .allowsHitTesting(false)
    }
}

/// Turns dropped items into a capture context: an image, a web URL, or text.
enum DropCapture {
    static let acceptedTypes: [UTType] = [.fileURL, .url, .image, .plainText]

    /// Returns true when the drop holds something capturable. `deliver` runs on the main actor.
    static func context(
        from providers: [NSItemProvider], deliver: @escaping @MainActor (GrabbedContext) -> Void
    ) -> Bool {
        guard let provider = providers.first else { return false }

        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            _ = provider.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                let context: GrabbedContext
                if let png = ContextGrabber.imagePNG(fromFile: url) {
                    context = .image(png, sourceApp: "Dropped Image", fromClipboard: false)
                } else if let text = try? String(contentsOf: url, encoding: .utf8), text.count < 200_000 {
                    context = .text(text, sourceApp: url.lastPathComponent)
                } else {
                    context = .text(url.path, sourceApp: "Dropped File")
                }
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
            _ = provider.loadObject(ofClass: URL.self) { url, _ in
                guard let url else { return }
                let context = GrabbedContext.text(url.absoluteString, sourceApp: "Dropped Link")
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        if provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) {
            _ = provider.loadDataRepresentation(forTypeIdentifier: UTType.image.identifier) { data, _ in
                guard let data, let image = NSImage(data: data),
                      let png = ContextGrabber.pngData(from: image)
                else { return }
                let context = GrabbedContext.image(png, sourceApp: "Dropped Image", fromClipboard: false)
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        if provider.canLoadObject(ofClass: String.self) {
            _ = provider.loadObject(ofClass: String.self) { text, _ in
                guard let text, !text.isEmpty else { return }
                let context = GrabbedContext.text(text, sourceApp: "Dropped Text")
                Task { @MainActor in deliver(context) }
            }
            return true
        }
        return false
    }
}
