import AppKit
import SwiftUI

/// Graphite Quiet colour tokens. Each one resolves per appearance, so a change to
/// `NSApp.appearance` (the theme picker) repaints every view without a reload.
/// Values are copied from `PICKS` in docs/design/explorations/kit/kit.js.
enum Palette {
    static let ground = dynamic(dark: 0x1E1E1E, light: 0xF5F5F7)
    static let panel = dynamic(dark: 0x2A2A2C, light: 0xFFFFFF)
    static let raised = dynamic(dark: 0x3A3A3C, light: 0xE1E1E6)
    static let sidebar = dynamic(dark: 0x262628, light: 0xEEEEF1)
    static let detail = dynamic(dark: 0x232325, light: 0xFBFBFD)
    static let segment = dynamic(dark: 0x2A2A2C, light: 0xE6E6EB)
    static let segmentOn = dynamic(dark: 0x48484A, light: 0xFFFFFF)

    static let text = dynamic(dark: 0xE8E8E8, light: 0x1D1D1F)
    static let text2 = dynamic(dark: 0x98989D, light: 0x6E6E73)
    static let text3 = dynamic(dark: 0x6C6C70, light: 0x8E8E93)

    /// Hairlines: white 10% / 15% on dark, black 9% / 15% on light.
    static let line = dynamic(dark: (0xFFFFFF, 0.10), light: (0x000000, 0.09))
    static let line2 = dynamic(dark: (0xFFFFFF, 0.15), light: (0x000000, 0.15))
    static let hover = dynamic(dark: (0xFFFFFF, 0.05), light: (0x000000, 0.04))

    /// The one colour: the primary button and agent activity.
    static let accent = dynamic(dark: 0x0A84FF, light: 0x0071E3)
    static let onAccent = Color.white
    static let ok = dynamic(dark: 0x4FB477, light: 0x2F9E4B)

    /// Area colours. Only ever small dots, never fills.
    static let areas: [Color] = [
        dynamic(dark: 0xD9A05B, light: 0xE8861C),
        dynamic(dark: 0xB592E8, light: 0x5A4FD0),
        dynamic(dark: 0x5FB98A, light: 0x3A9A4A),
        dynamic(dark: 0x58B5C4, light: 0x2F78F0),
        dynamic(dark: 0xD98A8A, light: 0xDC4A41),
    ]

    static let areasNS: [NSColor] = [
        dynamicNS(dark: 0xD9A05B, light: 0xE8861C),
        dynamicNS(dark: 0xB592E8, light: 0x5A4FD0),
        dynamicNS(dark: 0x5FB98A, light: 0x3A9A4A),
        dynamicNS(dark: 0x58B5C4, light: 0x2F78F0),
        dynamicNS(dark: 0xD98A8A, light: 0xDC4A41),
    ]

    /// A stable area colour for a space slug. Inbox and unknown areas stay grey.
    static func area(_ slug: String?) -> Color {
        guard let index = areaIndex(slug) else { return text3 }
        return areas[index]
    }

    static func areaIndex(_ slug: String?) -> Int? {
        guard let slug, !slug.isEmpty, slug != "inbox" else { return nil }
        let hash = slug.unicodeScalars.reduce(UInt64(5381)) { ($0 &* 33) &+ UInt64($1.value) }
        return Int(hash % UInt64(areas.count))
    }

    // MARK: - Shadows

    /// The one soft, low shadow. Always paired with a 1px ring (see `.ring()`).
    struct Shadow {
        let color: Color
        let radius: CGFloat
        let y: CGFloat
    }

    static let shadowNear = Shadow(color: dynamic(dark: (0x000000, 0.40), light: (0x000000, 0.06)), radius: 1, y: 1)
    static let shadowFar = Shadow(color: dynamic(dark: (0x000000, 0.55), light: (0x000000, 0.14)), radius: 14, y: 12)

    // MARK: - Builders

    static func dynamic(dark: UInt32, light: UInt32) -> Color {
        Color(nsColor: dynamicNS(dark: dark, light: light))
    }

    static func dynamic(dark: (UInt32, CGFloat), light: (UInt32, CGFloat)) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            isDark(appearance)
                ? NSColor(hex: dark.0, alpha: dark.1)
                : NSColor(hex: light.0, alpha: light.1)
        })
    }

    static func dynamicNS(dark: UInt32, light: UInt32) -> NSColor {
        NSColor(name: nil) { appearance in
            isDark(appearance) ? NSColor(hex: dark) : NSColor(hex: light)
        }
    }

    static func isDark(_ appearance: NSAppearance) -> Bool {
        appearance.bestMatch(from: [.darkAqua, .aqua, .vibrantDark, .vibrantLight]).map {
            $0 == .darkAqua || $0 == .vibrantDark
        } ?? false
    }
}

/// Corner radii and spacing from kit.css with the Quiet overrides.
enum Radius {
    static let control: CGFloat = 10
    static let card: CGFloat = 16
    static let box: CGFloat = 16
    static let window: CGFloat = 12
    static let chip: CGFloat = 6
    static let kbd: CGFloat = 4
}

enum Motion {
    /// Colour and state shifts: 150ms cubic-bezier(.4,0,.2,1).
    static let shift = Animation.timingCurve(0.4, 0, 0.2, 1, duration: 0.15)
    /// Reveals: cubic-bezier(.32,.72,0,1).
    static let reveal = Animation.timingCurve(0.32, 0.72, 0, 1, duration: 0.5)
    /// Ease-out-expo used by the capture prototype for settles.
    static let settle = Animation.timingCurve(0.19, 1, 0.22, 1, duration: 0.5)
    static let inOut = Animation.timingCurve(0.645, 0.045, 0.355, 1, duration: 0.3)

    static var reduceMotion: Bool {
        NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }
}

extension View {
    /// Depth: a 1px inset ring plus one soft, low shadow. Never a shadow without the ring.
    func raisedSurface(_ fill: Color = Palette.panel, radius: CGFloat = Radius.card, ring: Color = Palette.line2, shadow: Bool = true) -> some View {
        background {
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .fill(fill)
                .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(ring, lineWidth: 1))
                .shadow(color: shadow ? Palette.shadowNear.color : .clear, radius: Palette.shadowNear.radius, y: Palette.shadowNear.y)
                .shadow(color: shadow ? Palette.shadowFar.color : .clear, radius: Palette.shadowFar.radius, y: Palette.shadowFar.y)
        }
    }

    /// A flat surface with only the hairline ring.
    func ringed(_ fill: Color = .clear, radius: CGFloat = Radius.control, ring: Color = Palette.line) -> some View {
        background {
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .fill(fill)
                .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(ring, lineWidth: 1))
        }
    }

    func hairline(_ edge: Edge = .bottom, color: Color = Palette.line) -> some View {
        overlay(alignment: edge.alignment) {
            Rectangle().fill(color).frame(
                width: edge == .leading || edge == .trailing ? 1 : nil,
                height: edge == .top || edge == .bottom ? 1 : nil
            )
        }
    }
}

private extension Edge {
    var alignment: Alignment {
        switch self {
        case .top: .top
        case .bottom: .bottom
        case .leading: .leading
        case .trailing: .trailing
        }
    }
}
