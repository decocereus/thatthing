import SwiftUI

// Base controls, measured from kit.css (.chip, .btn, kbd, .tog, .seg, .lbl, .dot).

struct Dot: View {
    var color: Color = Palette.text3
    var size: CGFloat = 6
    var body: some View {
        Circle().fill(color).frame(width: size, height: size)
    }
}

struct SectionLabel: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        Text(text).textStyle(.label, Palette.text3)
    }
}

/// Area chip. Area colour stays out of chips (mono areas), so the dot is opt-in and grey by default.
struct Chip: View {
    let text: String
    var selected = false
    var dot: Color? = nil

    var body: some View {
        HStack(spacing: 6) {
            if let dot { Dot(color: dot) }
            Text(text).lineLimit(1)
        }
        .font(TextStyle.label.font)
        .tracking(TextStyle.label.tracking)
        .foregroundStyle(selected ? Palette.text : Palette.text2)
        .padding(.horizontal, 8)
        .frame(height: 22)
        .ringed(radius: Radius.chip)
    }
}

struct Kbd: View {
    let keys: String
    init(_ keys: String) { self.keys = keys }
    var body: some View {
        Text(keys)
            .font(Typeface.geist(11, weight: 500))
            .foregroundStyle(Palette.text2)
            .lineLimit(1)
            .fixedSize()
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .ringed(Palette.raised, radius: Radius.kbd, ring: Palette.line2)
    }
}

enum ButtonKind { case primary, outline, ghost }

struct QuietButtonStyle: ButtonStyle {
    var kind: ButtonKind = .primary
    var small = false
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Typeface.geist(small ? 12 : 12.5, weight: 500))
            .tracking(-0.011 * 12.5)
            .lineLimit(1)
            .foregroundStyle(kind == .primary ? Palette.onAccent : Palette.text)
            .padding(.horizontal, small ? 10 : 13)
            .frame(height: small ? 26 : 30)
            .background {
                RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                    .fill(kind == .primary ? Palette.accent : (configuration.isPressed ? Palette.hover : .clear))
                    .overlay {
                        if kind == .outline {
                            RoundedRectangle(cornerRadius: Radius.control, style: .continuous).strokeBorder(Palette.line2, lineWidth: 1)
                        }
                    }
            }
            .contentShape(RoundedRectangle(cornerRadius: Radius.control))
            .scaleEffect(configuration.isPressed ? 0.97 : 1)
            .opacity(isEnabled ? 1 : 0.4)
            .animation(Motion.shift, value: configuration.isPressed)
    }
}

extension ButtonStyle where Self == QuietButtonStyle {
    static var primary: QuietButtonStyle { QuietButtonStyle(kind: .primary) }
    static var outline: QuietButtonStyle { QuietButtonStyle(kind: .outline) }
    static var primarySmall: QuietButtonStyle { QuietButtonStyle(kind: .primary, small: true) }
    static var outlineSmall: QuietButtonStyle { QuietButtonStyle(kind: .outline, small: true) }
}

/// A plain hit target that dims on press. For icon buttons and rows.
struct PlainPressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .contentShape(Rectangle())
            .opacity(configuration.isPressed ? 0.7 : 1)
    }
}

/// The 30×18 switch from kit.css (.tog).
struct QuietToggleStyle: ToggleStyle {
    func makeBody(configuration: Configuration) -> some View {
        Button {
            withAnimation(Motion.shift) { configuration.isOn.toggle() }
        } label: {
            ZStack(alignment: configuration.isOn ? .trailing : .leading) {
                Capsule()
                    .fill(configuration.isOn ? Palette.accent : Palette.raised)
                    .overlay(Capsule().strokeBorder(configuration.isOn ? .clear : Palette.line, lineWidth: 1))
                Circle()
                    .fill(configuration.isOn ? Palette.onAccent : Palette.text3)
                    .frame(width: 12, height: 12)
                    .padding(3)
            }
            .frame(width: 30, height: 18)
        }
        .buttonStyle(PlainPressStyle())
        .accessibilityLabel(Text("Toggle"))
        .accessibilityValue(Text(configuration.isOn ? "On" : "Off"))
    }
}

/// Pill segmented control (.seg). Used for the main tabs and small pickers.
struct PillSegments<Item: Hashable>: View {
    let items: [Item]
    @Binding var selection: Item
    let title: (Item) -> String
    var itemPadding: CGFloat = 14
    var height: CGFloat = 24
    @Namespace private var ns

    var body: some View {
        HStack(spacing: 2) {
            ForEach(items, id: \.self) { item in
                let on = item == selection
                Button {
                    withAnimation(Motion.shift) { selection = item }
                } label: {
                    Text(title(item))
                        .font(Typeface.geist(12, weight: 500))
                        .tracking(-0.011 * 12)
                        .foregroundStyle(on ? Palette.text : Palette.text2)
                        .padding(.horizontal, itemPadding)
                        .frame(height: height)
                        .background {
                            if on {
                                Capsule().fill(Palette.segmentOn)
                                    .overlay(Capsule().strokeBorder(Palette.line, lineWidth: 1))
                                    .matchedGeometryEffect(id: "seg", in: ns)
                            }
                        }
                        .contentShape(Capsule())
                }
                .buttonStyle(PlainPressStyle())
            }
        }
        .padding(3)
        .background(Capsule().fill(Palette.segment))
    }
}

/// Kind glyph for a capture.
struct KindIcon: View {
    let kind: LibraryKind
    var size: CGFloat = 14
    var color: Color = Palette.text2
    var body: some View {
        IconView(kind.icon, size: size).foregroundStyle(color)
    }
}

/// Hover highlight for rows.
struct HoverRow: ViewModifier {
    var radius: CGFloat = Radius.control
    @State private var hovering = false
    func body(content: Content) -> some View {
        content
            .background(RoundedRectangle(cornerRadius: radius, style: .continuous).fill(hovering ? Palette.hover : .clear))
            .onHover { hovering = $0 }
            .animation(Motion.shift, value: hovering)
    }
}

extension View {
    func hoverRow(radius: CGFloat = Radius.control) -> some View { modifier(HoverRow(radius: radius)) }
}
