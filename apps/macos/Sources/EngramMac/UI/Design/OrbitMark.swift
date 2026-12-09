import AppKit
import SwiftUI

enum OrbitGeometry {
    static let ringRadius: CGFloat = 24
    static let coreRadius: CGFloat = 8.5

    static func dot(_ i: Int) -> (center: CGPoint, radius: CGFloat) {
        let t = CGFloat(i) / 6 * 2 * .pi - .pi / 2
        return (CGPoint(x: 50 + cos(t) * ringRadius, y: 50 + sin(t) * ringRadius), 3.4 + CGFloat(i) * 0.95)
    }
}

struct OrbitMark: View {
    var size: CGFloat = 30
    var tile: Bool = true
    var rotation: Angle = .zero
    var pulses: [CGFloat] = Array(repeating: 1, count: 6)
    var coreColor: Color = Palette.accent
    var coreScale: CGFloat = 1
    var dotColor: Color? = nil

    var body: some View {
        ZStack {
            if tile {
                RoundedRectangle(cornerRadius: size * 0.24, style: .continuous)
                    .fill(Palette.text)
            }
            Canvas { context, canvasSize in
                let s = canvasSize.width / 100
                let dots = dotColor ?? (tile ? Palette.ground : Palette.text)
                for i in 0..<6 {
                    let (c, r) = OrbitGeometry.dot(i)
                    let p = rotate(c, by: rotation.radians)
                    let rr = r * (i < pulses.count ? pulses[i] : 1) * s
                    context.fill(
                        Path(ellipseIn: CGRect(x: p.x * s - rr, y: p.y * s - rr, width: rr * 2, height: rr * 2)), with: .color(dots))
                }
                let cr = OrbitGeometry.coreRadius * coreScale * s
                context.fill(
                    Path(ellipseIn: CGRect(x: 50 * s - cr, y: 50 * s - cr, width: cr * 2, height: cr * 2)), with: .color(coreColor))
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }

    private func rotate(_ p: CGPoint, by a: CGFloat) -> CGPoint {
        let dx = p.x - 50
        let dy = p.y - 50
        return CGPoint(x: 50 + dx * cos(a) - dy * sin(a), y: 50 + dx * sin(a) + dy * cos(a))
    }
}

extension OrbitMark {
    static func menuBarImage(size: CGFloat = 16, coreFill: NSColor? = nil) -> NSImage {
        let image = NSImage(size: NSSize(width: size, height: size), flipped: true) { rect in
            let s = rect.width / 72
            NSColor.black.setFill()
            for i in 0..<6 {
                let t = CGFloat(i) / 6 * 2 * .pi - .pi / 2
                let c = CGPoint(x: (50 + cos(t) * 25 - 14) * s, y: (50 + sin(t) * 25 - 14) * s)
                let r = (4.2 + CGFloat(i) * 0.9) * s
                NSBezierPath(ovalIn: NSRect(x: c.x - r, y: c.y - r, width: r * 2, height: r * 2)).fill()
            }
            (coreFill ?? .black).setFill()
            let r = 10 * s
            NSBezierPath(ovalIn: NSRect(x: 36 * s - r, y: 36 * s - r, width: r * 2, height: r * 2)).fill()
            return true
        }
        image.isTemplate = coreFill == nil
        return image
    }

    static func appIconImage(size: CGFloat = 512) -> NSImage {
        NSImage(size: NSSize(width: size, height: size), flipped: true) { rect in
            let inset = rect.width * 0.1
            let tile = rect.insetBy(dx: inset, dy: inset)
            let path = NSBezierPath(roundedRect: tile, xRadius: tile.width * 0.24, yRadius: tile.width * 0.24)
            NSColor(hex: 0xF5F5F7).setFill()
            path.fill()
            NSColor(hex: 0x000000, alpha: 0.12).setStroke()
            path.lineWidth = max(1, rect.width / 512)
            path.stroke()
            let s = tile.width / 100
            NSColor(hex: 0x1D1D1F).setFill()
            for i in 0..<6 {
                let (c, r) = OrbitGeometry.dot(i)
                NSBezierPath(
                    ovalIn: NSRect(x: tile.minX + (c.x - r) * s, y: tile.minY + (c.y - r) * s, width: r * 2 * s, height: r * 2 * s)
                ).fill()
            }
            NSColor(hex: 0x0A84FF).setFill()
            let cr = OrbitGeometry.coreRadius * s
            NSBezierPath(ovalIn: NSRect(x: tile.midX - cr, y: tile.midY - cr, width: cr * 2, height: cr * 2)).fill()
            return true
        }
    }
}
