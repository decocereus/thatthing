import AppKit
import SwiftUI

/// Use the same curves for the live capture animation, menu bar and Dock.
struct ThatThingMark: View {
    static let waveCount = 3
    var size: CGFloat = 30
    var tile = false
    var pulses: [CGFloat] = []
    var coreColor: Color = Palette.sun
    var coreScale: CGFloat = 1

    var body: some View {
        Canvas { context, bounds in
            let width = bounds.width * (tile ? 0.82 : 1)
            context.translateBy(x: (bounds.width - width) / 2, y: (bounds.height - width) / 2)
            context.scaleBy(x: width / 100, y: width / 100)
            context.fill(Path(ellipseIn: Self.sun(scale: coreScale)), with: .color(coreColor))
            for i in 0..<Self.waveCount {
                let pulse = pulses.indices.contains(i) ? pulses[i] : 1
                context.stroke(
                    Path(Self.wave(i, amplitude: pulse)), with: .color(Palette.text),
                    style: StrokeStyle(lineWidth: Self.weight(i), lineCap: .round))
            }
        }
        .frame(width: size, height: size)
        .background {
            if tile { RoundedRectangle(cornerRadius: size * 0.24, style: .continuous).fill(Palette.raised) }
        }
        .accessibilityHidden(true)
    }

    private static func sun(scale: CGFloat) -> CGRect {
        let r = 12 * scale
        return CGRect(x: 50 - r, y: 28 - r, width: r * 2, height: r * 2)
    }

    private static func weight(_ index: Int) -> CGFloat { 4 + CGFloat(index) * 0.6 }

    private static func wave(_ index: Int, amplitude: CGFloat = 1) -> CGPath {
        let inset = 12 - 4 * CGFloat(index)
        let y = 48 + 13 * CGFloat(index)
        let path = CGMutablePath()
        path.move(to: CGPoint(x: inset, y: y))
        path.addCurve(
            to: CGPoint(x: 50, y: y + 7 * amplitude),
            control1: CGPoint(x: 30, y: y - 12 * amplitude),
            control2: CGPoint(x: 36, y: y + 7 * amplitude))
        path.addCurve(
            to: CGPoint(x: 100 - inset, y: y),
            control1: CGPoint(x: 64, y: y + 7 * amplitude),
            control2: CGPoint(x: 70, y: y - 12 * amplitude))
        return path
    }

    static func menuBarImage(size: CGFloat = 18, coreFill: NSColor? = nil) -> NSImage {
        let image = NSImage(size: NSSize(width: size, height: size), flipped: true) { rect in
            draw(in: rect, ink: .black, sunColor: coreFill ?? .black)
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
            NSColor(hex: 0xFFF7EB).setFill()
            path.fill()
            NSColor(hex: 0x102443, alpha: 0.15).setStroke()
            path.lineWidth = max(1, rect.width / 512)
            path.stroke()
            draw(in: tile.insetBy(dx: inset, dy: inset), ink: NSColor(hex: 0x102443), sunColor: NSColor(hex: 0xEB5127))
            return true
        }
    }

    private static func draw(in rect: CGRect, ink: NSColor, sunColor: NSColor) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        context.saveGState()
        defer { context.restoreGState() }
        context.translateBy(x: rect.minX, y: rect.minY)
        context.scaleBy(x: rect.width / 100, y: rect.height / 100)
        context.setFillColor(sunColor.cgColor)
        context.fillEllipse(in: sun(scale: 1))
        context.setStrokeColor(ink.cgColor)
        context.setLineCap(.round)
        for i in 0..<waveCount {
            context.setLineWidth(rect.width < 32 ? 7 : weight(i))
            context.addPath(wave(i))
            context.strokePath()
        }
    }
}
