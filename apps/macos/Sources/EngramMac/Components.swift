import AppKit
import SwiftUI

// MARK: - AppKit bridges

/// Behind-window blur for the HUD and other glass panes.
struct VisualEffectBackground: NSViewRepresentable {
    var material: NSVisualEffectView.Material = .hudWindow
    var blendingMode: NSVisualEffectView.BlendingMode = .behindWindow

    func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.state = .active
        return view
    }

    func updateNSView(_ view: NSVisualEffectView, context: Context) {
        view.material = material
        view.blendingMode = blendingMode
    }
}

/// An empty region that drags the window. It sits behind a titlebar strip's controls,
/// so buttons and text fields in front of it keep their clicks.
struct WindowDragArea: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView { DragView() }

    func updateNSView(_ view: NSView, context: Context) {}

    private final class DragView: NSView {
        override var mouseDownCanMoveWindow: Bool { true }

        override func mouseDown(with event: NSEvent) {
            guard event.clickCount == 2 else {
                window?.performDrag(with: event)
                return
            }
            // A double-click does what it does on a standard titlebar.
            switch UserDefaults.standard.string(forKey: "AppleActionOnDoubleClick") {
            case "Minimize": window?.performMiniaturize(nil)
            case "None": break
            default: window?.performZoom(nil)
            }
        }
    }
}

/// The strip across the top of a column. It drags the window and holds the column's toolbar.
struct TitlebarStrip<Content: View>: View {
    var horizontalPadding: CGFloat = 12
    @ViewBuilder var content: () -> Content

    var body: some View {
        HStack(spacing: 8) {
            content()
        }
        .padding(.horizontal, horizontalPadding)
        .frame(maxWidth: .infinity)
        .frame(height: Theme.Metrics.titlebarHeight)
        .background(WindowDragArea())
    }
}

/// Goes first in the strip of the column next to the sidebar. While the sidebar is hidden,
/// it clears the traffic lights and offers the button that brings the sidebar back.
struct SidebarRevealControls: View {
    @ObservedObject var router: AppRouter

    var body: some View {
        if !router.sidebarVisible {
            HStack(spacing: 4) {
                Color.clear
                    .frame(width: router.isFullScreen ? 0 : Theme.Metrics.trafficLightInset - 8, height: 1)
                SidebarToggleButton(router: router)
            }
            .transition(.opacity)
        }
    }
}

struct SidebarToggleButton: View {
    @ObservedObject var router: AppRouter

    var body: some View {
        IconButton(
            symbol: "sidebar.left",
            help: router.sidebarVisible ? "Hide Sidebar (⌃⌘S)" : "Show Sidebar (⌃⌘S)",
            size: 26
        ) {
            router.sidebarVisible.toggle()
        }
    }
}

enum Clipboard {
    static func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
}

// MARK: - Images

@MainActor
final class ImageCache {
    static let shared = ImageCache()
    private let cache = NSCache<NSURL, NSImage>()

    private init() {
        cache.countLimit = 300
    }

    func cached(_ url: URL) -> NSImage? {
        cache.object(forKey: url as NSURL)
    }

    func load(_ url: URL) async -> NSImage? {
        if let hit = cached(url) { return hit }
        var request = URLRequest(url: url)
        request.timeoutInterval = 20
        guard let (data, response) = try? await URLSession.shared.data(for: request),
              (response as? HTTPURLResponse)?.statusCode ?? 200 < 400,
              let image = NSImage(data: data)
        else { return nil }
        cache.setObject(image, forKey: url as NSURL)
        return image
    }
}

/// A remote image that keeps its decoded bitmap, so list rows don't flicker while scrolling.
struct CachedImage<Placeholder: View>: View {
    let url: URL?
    var contentMode: ContentMode = .fill
    @ViewBuilder var placeholder: () -> Placeholder

    @State private var image: NSImage?

    var body: some View {
        ZStack {
            if let image {
                Image(nsImage: image)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: contentMode)
                    .transition(.opacity)
            } else {
                placeholder()
            }
        }
        .task(id: url) {
            guard let url else {
                image = nil
                return
            }
            if let hit = ImageCache.shared.cached(url) {
                image = hit
                return
            }
            image = nil
            let loaded = await ImageCache.shared.load(url)
            guard !Task.isCancelled else { return }
            withAnimation(.easeOut(duration: 0.18)) { image = loaded }
        }
    }
}

/// A capture thumbnail with a neutral placeholder and an optional duration badge.
struct Thumbnail: View {
    let url: URL?
    let kind: CaptureKind
    var duration: Int?
    var cornerRadius: CGFloat = Theme.Radius.thumbnail

    var body: some View {
        Color.clear
            .overlay {
                CachedImage(url: url) {
                    ZStack {
                        Theme.subtleFill
                        Image(systemName: kind.symbol)
                            .font(.system(size: 16, weight: .regular))
                            .foregroundStyle(.tertiary)
                    }
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .overlay(alignment: .bottomTrailing) {
                if let duration {
                    DurationBadge(seconds: duration).padding(4)
                }
            }
            .overlay {
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .strokeBorder(Color.primary.opacity(0.1), lineWidth: 0.5)
            }
    }
}

struct DurationBadge: View {
    let seconds: Int

    var body: some View {
        Text(Format.duration(seconds))
            .font(.system(size: 10, weight: .semibold).monospacedDigit())
            .foregroundStyle(.white)
            .padding(.horizontal, 4)
            .padding(.vertical, 1.5)
            .background(.black.opacity(0.78), in: RoundedRectangle(cornerRadius: 4, style: .continuous))
    }
}

// MARK: - Badges and chips

struct TypeBadge: View {
    let kind: CaptureKind
    var showsIcon: Bool = true

    var body: some View {
        HStack(spacing: 4) {
            if showsIcon {
                Image(systemName: kind.symbol).font(.system(size: 9.5, weight: .medium))
            }
            Text(kind.singular).font(.system(size: 10.5, weight: .medium))
        }
        .foregroundStyle(.secondary)
        .padding(.horizontal, 6.5)
        .padding(.vertical, 2.5)
        .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
        .fixedSize()
    }
}

struct TagChip: View {
    let tag: String
    var tint: Color = .secondary
    var onRemove: (() -> Void)?

    var body: some View {
        HStack(spacing: 3) {
            Text("#\(tag)")
                .font(.system(size: 11, weight: .medium))
                .lineLimit(1)
            if let onRemove {
                Button(action: onRemove) {
                    Image(systemName: "xmark")
                        .font(.system(size: 7.5, weight: .bold))
                        .opacity(0.7)
                        .frame(width: 12, height: 12)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("Remove #\(tag)")
            }
        }
        .foregroundStyle(tint)
        .padding(.leading, 7)
        .padding(.trailing, onRemove == nil ? 7 : 4)
        .frame(height: 22)
        .background(tint.opacity(0.1), in: RoundedRectangle(cornerRadius: 5, style: .continuous))
    }
}

struct SpacePill: View {
    let slug: String
    let name: String

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: Theme.spaceSymbol(slug)).font(.system(size: 9, weight: .medium))
            Text(name).font(.system(size: 10.5, weight: .medium)).lineLimit(1)
        }
        .foregroundStyle(.secondary)
        .padding(.horizontal, 6.5)
        .padding(.vertical, 2.5)
        .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
    }
}

/// A keyboard key, as drawn in shortcut hints.
struct KeyCap: View {
    let label: String

    init(_ label: String) { self.label = label }

    var body: some View {
        Text(label)
            .font(.system(size: 10.5, weight: .semibold, design: .rounded))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 5)
            .frame(minWidth: 19, minHeight: 18)
            .background(Color.primary.opacity(0.08), in: RoundedRectangle(cornerRadius: 4.5, style: .continuous))
            .overlay {
                RoundedRectangle(cornerRadius: 4.5, style: .continuous)
                    .strokeBorder(Color.primary.opacity(0.1), lineWidth: 0.5)
            }
    }
}

/// The user's intent, set as a quotation with an accent rule. Used on cards, in the HUD, and in the reader.
struct IntentQuote: View {
    let text: String
    var size: CGFloat = 13
    var lineLimit: Int? = 2

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            RoundedRectangle(cornerRadius: 1.5)
                .fill(Theme.accent)
                .frame(width: 2.5)
            Text(text)
                .font(Theme.intentFont(size: size))
                .foregroundStyle(.primary.opacity(0.88))
                .lineLimit(lineLimit)
                .lineSpacing(1.5)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - Buttons

/// The solid button for the one primary action in a view. It takes the text color, not a brand color.
struct PrimaryButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 12, weight: .semibold))
            .foregroundStyle(Theme.onPrimary)
            .padding(.horizontal, 10)
            .frame(height: 26)
            .background(
                Color.primary.opacity(configuration.isPressed ? 0.78 : 0.92),
                in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
            )
            .opacity(isEnabled ? 1 : 0.35)
            .contentShape(RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous))
    }
}

/// A quiet filled button for secondary actions.
struct SoftButtonStyle: ButtonStyle {
    var tint: Color = .primary
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 12, weight: .medium))
            .foregroundStyle(tint.opacity(isEnabled ? 0.88 : 0.4))
            .padding(.horizontal, 9)
            .frame(height: 24)
            .background(
                tint.opacity(configuration.isPressed ? 0.14 : 0.075),
                in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous))
    }
}

/// A square icon button that lights up on hover.
struct IconButton: View {
    let symbol: String
    let help: String
    var tint: Color = .secondary
    var isActive: Bool = false
    var isBusy: Bool = false
    var size: CGFloat = 28
    let action: () -> Void

    @State private var isHovered = false

    var body: some View {
        Button(action: action) {
            ZStack {
                if isBusy {
                    ProgressView().controlSize(.small).scaleEffect(0.7)
                } else {
                    Image(systemName: symbol)
                        .font(.system(size: size * 0.47, weight: .regular))
                        .foregroundStyle(isActive || isHovered ? Color.primary : tint)
                }
            }
            .frame(width: size, height: size)
            .background(
                isHovered || isActive ? Theme.hoverFill : .clear,
                in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(isBusy)
        .onHover { isHovered = $0 }
        .help(help)
        .accessibilityLabel(help)
    }
}

/// A menu with a quiet text trigger. The menu content stays native; only the trigger is styled.
struct PillMenu<Content: View>: View {
    let title: String
    var symbol: String?
    var tint: Color = .primary
    var isHighlighted: Bool = false
    @ViewBuilder var content: () -> Content

    var body: some View {
        Menu {
            content()
        } label: {
            HStack(spacing: 5) {
                if let symbol {
                    Image(systemName: symbol).font(.system(size: 10, weight: .medium))
                }
                Text(title).font(.system(size: 11.5, weight: .medium)).lineLimit(1)
                Image(systemName: "chevron.down").font(.system(size: 7.5, weight: .semibold)).opacity(0.55)
            }
            .foregroundStyle(tint.opacity(isHighlighted ? 1 : 0.72))
            .padding(.horizontal, 8)
            .frame(height: 24)
            .background(
                isHighlighted ? Color.primary.opacity(0.1) : Theme.subtleFill,
                in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
    }
}

/// A toggleable filter. Off is plain text; on gets a neutral fill.
struct FilterPill: View {
    let title: String
    var symbol: String?
    let isOn: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4.5) {
                if let symbol {
                    Image(systemName: symbol).font(.system(size: 9.5, weight: .medium))
                }
                Text(title).font(.system(size: 11.5, weight: .medium))
            }
            .foregroundStyle(Color.primary.opacity(isOn ? 1 : 0.72))
            .padding(.horizontal, 8)
            .frame(height: 24)
            .background(
                isOn ? Color.primary.opacity(0.1) : Theme.subtleFill,
                in: RoundedRectangle(cornerRadius: Theme.Radius.control, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(isOn ? .isSelected : [])
    }
}

// MARK: - Feedback

/// A brief confirmation, like "Saved to Video Editing".
struct ToastView: View {
    let message: String
    var symbol: String = "checkmark.circle.fill"
    var tint: Color = Theme.success

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(tint)
                .symbolEffect(.bounce, value: message)
            Text(message)
                .font(.system(size: 12.5, weight: .medium))
                .lineLimit(1)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.regularMaterial, in: Capsule())
        .overlay { Capsule().strokeBorder(Color.primary.opacity(0.12), lineWidth: 0.5) }
        .shadow(color: .black.opacity(0.18), radius: 10, y: 4)
    }
}

/// A shortcut hint row: a key combination and what it does.
struct ShortcutHint: View {
    let keys: [String]
    let label: String

    var body: some View {
        HStack(spacing: 5) {
            HStack(spacing: 2) {
                ForEach(keys, id: \.self) { KeyCap($0) }
            }
            Text(label).font(.system(size: 11.5)).foregroundStyle(.secondary)
        }
    }
}

// MARK: - Layout

/// Wraps children onto as many rows as needed. Used for tag chips.
struct FlowLayout: Layout {
    var spacing: CGFloat = 6
    var lineSpacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        arrange(subviews, in: proposal.width ?? .infinity).size
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let arrangement = arrange(subviews, in: bounds.width)
        for (index, origin) in arrangement.origins.enumerated() {
            subviews[index].place(
                at: CGPoint(x: bounds.minX + origin.x, y: bounds.minY + origin.y),
                proposal: ProposedViewSize(arrangement.sizes[index])
            )
        }
    }

    private func arrange(_ subviews: Subviews, in width: CGFloat) -> (origins: [CGPoint], sizes: [CGSize], size: CGSize) {
        var origins: [CGPoint] = []
        var sizes: [CGSize] = []
        var x: CGFloat = 0
        var y: CGFloat = 0
        var rowHeight: CGFloat = 0
        var widest: CGFloat = 0

        for subview in subviews {
            var size = subview.sizeThatFits(.unspecified)
            if size.width > width { size.width = width }
            if x > 0, x + size.width > width {
                x = 0
                y += rowHeight + lineSpacing
                rowHeight = 0
            }
            origins.append(CGPoint(x: x, y: y))
            sizes.append(size)
            x += size.width + spacing
            rowHeight = max(rowHeight, size.height)
            widest = max(widest, x - spacing)
        }
        return (origins, sizes, CGSize(width: widest, height: y + rowHeight))
    }
}
