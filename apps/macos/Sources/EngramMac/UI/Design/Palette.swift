import AppKit
import SwiftUI

enum Palette {
    static let ground = dynamic(dark: 0x1C1D20, light: 0xFFFFFF)
    static let panel = dynamic(dark: 0x252629, light: 0xFFFFFF)
    static let raised = dynamic(dark: 0x37393D, light: 0xEFF0F2)
    static let sidebar = dynamic(dark: 0x17181A, light: 0xF6F6F7)
    static let selection = dynamic(dark: 0x303135, light: 0xE7E7EA)
    static let segment = dynamic(dark: 0x252629, light: 0xEDEEF0)
    static let segmentOn = dynamic(dark: 0x424349, light: 0xFFFFFF)

    static let text = dynamic(dark: 0xF4F4F5, light: 0x202125)
    static let text2 = dynamic(dark: 0xBFC1C7, light: 0x51535A)
    static let text3 = dynamic(dark: 0x999DA7, light: 0x6D7079)

    static let line = dynamic(dark: (0xFFFFFF, 0.10), light: (0x202125, 0.085))
    static let line2 = dynamic(dark: (0xFFFFFF, 0.15), light: (0x202125, 0.14))
    static let hover = dynamic(dark: (0xFFFFFF, 0.05), light: (0x202125, 0.045))

    static let accent = dynamic(dark: 0x93BFFA, light: 0x235C97)
    static let onAccent = dynamic(dark: 0x202125, light: 0xFFFFFF)
    static let sun = dynamic(dark: 0xFF8055, light: 0xEB5127)
    static let ok = dynamic(dark: 0x76CB9F, light: 0x338954)

    static let areas: [Color] = [
        dynamic(dark: 0xEDB269, light: 0xBA6D1C),
        dynamic(dark: 0xB9A6F6, light: 0x7561AE),
        dynamic(dark: 0x69D2B6, light: 0x22816C),
        dynamic(dark: 0x78BFFE, light: 0x286CA5),
        dynamic(dark: 0xFF8967, light: 0xCF492B),
    ]

    static func area(_ slug: String?) -> Color {
        guard let index = areaIndex(slug) else { return text3 }
        return areas[index]
    }

    static func areaIndex(_ slug: String?) -> Int? {
        guard let slug, !slug.isEmpty, slug != "inbox" else { return nil }
        let hash = slug.unicodeScalars.reduce(UInt64(5381)) { ($0 &* 33) &+ UInt64($1.value) }
        return Int(hash % UInt64(areas.count))
    }

    struct Shadow {
        let color: Color
        let radius: CGFloat
        let y: CGFloat
    }

    static let shadowNear = Shadow(color: dynamic(dark: (0x000000, 0.40), light: (0x000000, 0.06)), radius: 1, y: 1)
    static let shadowFar = Shadow(color: dynamic(dark: (0x000000, 0.55), light: (0x000000, 0.14)), radius: 14, y: 12)

    static func dynamic(dark: UInt32, light: UInt32) -> Color {
        Color(nsColor: dynamicNS(dark: dark, light: light))
    }

    static func dynamic(dark: (UInt32, CGFloat), light: (UInt32, CGFloat)) -> Color {
        Color(
            nsColor: NSColor(name: nil) { appearance in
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

enum Radius {
    static let control: CGFloat = 10
    static let card: CGFloat = 16
    static let box: CGFloat = 16
    static let chip: CGFloat = 6
    static let kbd: CGFloat = 4
}

enum Motion {
    static let shift = Animation.timingCurve(0.4, 0, 0.2, 1, duration: 0.15)
    static let reveal = Animation.timingCurve(0.32, 0.72, 0, 1, duration: 0.5)
    static let settle = Animation.timingCurve(0.19, 1, 0.22, 1, duration: 0.5)

    static var reduceMotion: Bool {
        NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }
}

extension View {
    func raisedSurface(_ fill: Color = Palette.panel, radius: CGFloat = Radius.card, ring: Color = Palette.line2, shadow: Bool = true)
        -> some View
    {
        background {
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .fill(fill)
                .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(ring, lineWidth: 1))
                .shadow(color: shadow ? Palette.shadowNear.color : .clear, radius: Palette.shadowNear.radius, y: Palette.shadowNear.y)
                .shadow(color: shadow ? Palette.shadowFar.color : .clear, radius: Palette.shadowFar.radius, y: Palette.shadowFar.y)
        }
    }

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

extension Edge {
    fileprivate var alignment: Alignment {
        switch self {
        case .top: .top
        case .bottom: .bottom
        case .leading: .leading
        case .trailing: .trailing
        }
    }
}
