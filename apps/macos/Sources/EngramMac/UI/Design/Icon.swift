import SwiftUI

/// The design's line icons: 16-unit SVG paths stroked at 1.4 with round caps,
/// copied from `P` in docs/design/explorations/kit/kit.js.
enum Icon: String {
    case note, article, video, image, up, link, edit, chev, plus, settings, library, grip, right, left, check, close, arrowUpRight, globe

    var path: String {
        switch self {
        case .note: "M3.5 2.5h9v11h-9z M6 6h4 M6 8.5h4 M6 11h2"
        case .article, .globe: "M8 2a6 6 0 1 0 0 12a6 6 0 0 0 0-12 M2 8h12 M8 2c2.2 2 2.2 10 0 12 M8 2c-2.2 2-2.2 10 0 12"
        case .video: "M2.5 3.5h11v9h-11z M6.8 6l3 2-3 2z"
        case .image: "M2.5 3.5h11v9h-11z M2.5 10.5l3-3 3 3 2-2 3 3"
        case .up: "M8 12.5v-9 M4.5 7l3.5-3.5 3.5 3.5"
        case .link: "M6.5 9.5l3-3 M7 4.5l1-1a2.5 2.5 0 0 1 3.5 3.5l-1 1 M9 11.5l-1 1a2.5 2.5 0 0 1-3.5-3.5l1-1"
        case .edit: "M3 13l.5-2.5 7-7 2 2-7 7z"
        case .chev: "M4.5 6.5l3.5 3.5 3.5-3.5"
        case .plus: "M8 3.5v9 M3.5 8h9"
        case .settings: "M3 5h6 M12 5h1 M3 11h1 M7 11h6 M10.5 3.5v3 M5.5 9.5v3"
        case .library: "M3 3.5h4v4h-4z M9 3.5h4v4h-4z M3 9.5h4v3h-4z M9 9.5h4v3h-4z"
        case .grip: "M6 4v.01 M10 4v.01 M6 8v.01 M10 8v.01 M6 12v.01 M10 12v.01"
        case .right: "M6.5 4.5l3.5 3.5-3.5 3.5"
        case .left: "M9.5 4.5l-3.5 3.5 3.5 3.5"
        case .check: "M3.5 8.5l3 3 6-7"
        case .close: "M4.5 4.5l7 7 M11.5 4.5l-7 7"
        case .arrowUpRight: "M5 11l6-6 M6 5h5v5"
        }
    }
}

struct IconView: View {
    let icon: Icon
    var size: CGFloat = 14
    var lineWidth: CGFloat = 1.4

    init(_ icon: Icon, size: CGFloat = 14, lineWidth: CGFloat = 1.4) {
        self.icon = icon
        self.size = size
        self.lineWidth = lineWidth
    }

    var body: some View {
        SVGPathShape(d: icon.path)
            .stroke(style: StrokeStyle(lineWidth: lineWidth * size / 16, lineCap: .round, lineJoin: .round))
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}

/// A tiny SVG path parser: M L H V C A Z, absolute and relative. Arcs are flattened.
struct SVGPathShape: Shape {
    let d: String
    var viewBox: CGFloat = 16

    func path(in rect: CGRect) -> Path {
        guard rect.width > 0, rect.height > 0, viewBox > 0 else { return Path() }
        let s = min(rect.width, rect.height) / viewBox
        let base = SVGPathShape.cache(d)
        return base.applying(CGAffineTransform(scaleX: s, y: s).translatedBy(x: rect.minX / s, y: rect.minY / s))
    }

    private static let lock = NSLock()
    nonisolated(unsafe) private static var parsed: [String: Path] = [:]
    private static func cache(_ d: String) -> Path {
        lock.withLock {
            if let p = parsed[d] { return p }
            let p = parse(d)
            parsed[d] = p
            return p
        }
    }

    static func parse(_ d: String) -> Path {
        var path = Path()
        var tokens = tokenize(d)[...]
        var cmd: Character = "M"
        var cur = CGPoint.zero
        var start = CGPoint.zero
        func num() -> CGFloat {
            guard case .number(let v)? = tokens.first else { return 0 }
            tokens = tokens.dropFirst()
            return v
        }
        func hasNumber() -> Bool {
            if case .number? = tokens.first { return true }
            return false
        }
        while let t = tokens.first {
            if case .command(let c) = t {
                cmd = c
                tokens = tokens.dropFirst()
            }
            let rel = cmd.isLowercase
            switch cmd.uppercased().first! {
            case "M":
                var p = CGPoint(x: num(), y: num())
                if rel { p = p + cur }
                path.move(to: p)
                cur = p
                start = p
                cmd = rel ? "l" : "L"
            case "L":
                var p = CGPoint(x: num(), y: num())
                if rel { p = p + cur }
                path.addLine(to: p)
                cur = p
            case "H":
                var x = num()
                if rel { x += cur.x }
                cur = CGPoint(x: x, y: cur.y)
                path.addLine(to: cur)
            case "V":
                var y = num()
                if rel { y += cur.y }
                cur = CGPoint(x: cur.x, y: y)
                path.addLine(to: cur)
            case "C":
                var c1 = CGPoint(x: num(), y: num())
                var c2 = CGPoint(x: num(), y: num())
                var p = CGPoint(x: num(), y: num())
                if rel {
                    c1 = c1 + cur
                    c2 = c2 + cur
                    p = p + cur
                }
                path.addCurve(to: p, control1: c1, control2: c2)
                cur = p
            case "A":
                let r = num()
                _ = num()
                _ = num()
                let large = num() != 0
                let sweep = num() != 0
                var p = CGPoint(x: num(), y: num())
                if rel { p = p + cur }
                addArc(&path, from: cur, to: p, r: r, large: large, sweep: sweep)
                cur = p
            case "Z":
                path.closeSubpath()
                cur = start
                while hasNumber() { tokens = tokens.dropFirst() }
                continue
            default:
                tokens = tokens.dropFirst()
            }
        }
        return path
    }

    private static func addArc(_ path: inout Path, from p1: CGPoint, to p2: CGPoint, r rIn: CGFloat, large: Bool, sweep: Bool) {
        let x1p = (p1.x - p2.x) / 2
        let y1p = (p1.y - p2.y) / 2
        var r = abs(rIn)
        let lambda = (x1p * x1p + y1p * y1p) / (r * r)
        if lambda > 1 { r *= sqrt(lambda) }
        let num = r * r - (x1p * x1p + y1p * y1p)
        let den = x1p * x1p + y1p * y1p
        var coef = den == 0 ? 0 : sqrt(max(0, num / den))
        if large == sweep { coef = -coef }
        let cxp = coef * y1p
        let cyp = -coef * x1p
        let c = CGPoint(x: cxp + (p1.x + p2.x) / 2, y: cyp + (p1.y + p2.y) / 2)
        let a1 = atan2((y1p - cyp) / r, (x1p - cxp) / r)
        var da = atan2((-y1p - cyp) / r, (-x1p - cxp) / r) - a1
        if !sweep && da > 0 { da -= 2 * .pi }
        if sweep && da < 0 { da += 2 * .pi }
        let steps = max(6, Int(abs(da) / (.pi / 16)))
        for i in 1...steps {
            let a = a1 + da * CGFloat(i) / CGFloat(steps)
            path.addLine(to: CGPoint(x: c.x + r * cos(a), y: c.y + r * sin(a)))
        }
    }

    private enum Token {
        case command(Character)
        case number(CGFloat)
    }

    private static func tokenize(_ d: String) -> [Token] {
        var out: [Token] = []
        var buf = ""
        func flush() {
            if !buf.isEmpty, let v = Double(buf) { out.append(.number(CGFloat(v))) }
            buf = ""
        }
        for ch in d {
            if ch.isLetter {
                flush()
                out.append(.command(ch))
            } else if ch == "-" {
                if let last = buf.last, last == "e" {
                    buf.append(ch)
                } else {
                    flush()
                    buf = "-"
                }
            } else if ch == "." {
                if buf.contains(".") { flush() }
                buf.append(ch)
            } else if ch.isNumber {
                buf.append(ch)
            } else {
                flush()
            }
        }
        flush()
        return out
    }
}

private func + (a: CGPoint, b: CGPoint) -> CGPoint { CGPoint(x: a.x + b.x, y: a.y + b.y) }
