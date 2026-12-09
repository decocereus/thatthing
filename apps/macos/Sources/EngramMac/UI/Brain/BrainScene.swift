import AppKit
import SwiftUI

/// Camera, level transitions and hit-testing for the Brain. Positions come from
/// `GET /api/brain/graph` (x, y, z in [-1, 1]); this only projects and animates them.
@MainActor
final class BrainScene: ObservableObject {
    @Published private(set) var graph: BrainGraph?
    @Published private(set) var loading = false
    @Published var hoveredArea: String?
    @Published var hoveredNode: String?

    /// Precomputed per-graph indices so `Canvas` draws and hover hit-tests stay O(1) without
    /// rebuilding filters/dictionaries 60–120 times per second.
    private(set) var captures: [BrainNode] = []
    private(set) var areas: [BrainNode] = []
    private(set) var nodesByID: [String: BrainNode] = [:]
    private(set) var nodeArea: [String: String] = [:]

    /// Camera in layout units. Eased toward the targets each frame.
    private(set) var camX: Double = 0, camY: Double = 0, camZoom: Double = 1
    private var targetX: Double = 0, targetY: Double = 0, targetZoom: Double = 1
    /// 0 = level hidden, 1 = shown. Eased.
    private(set) var levelAlpha: Double = 0
    private var targetAlpha: Double = 1
    private var lastFrame = Date()

    /// Mouse parallax, -1...1, eased.
    private var mx: Double = 0, my: Double = 0
    var pointer: CGPoint?

    /// When each node id was first seen, so new saves land with a ripple.
    private var firstSeen: [String: Date] = [:]
    private var knownRoot: String?

    /// Last frame's screen positions, for hit tests.
    private(set) var projected: [String: (point: CGPoint, radius: CGFloat)] = [:]
    private(set) var areaLabels: [String: CGRect] = [:]

    private let client: DaemonClient
    private var pending: Task<Void, Never>?

    init(client: DaemonClient) {
        self.client = client
    }

    var isRoot: Bool { (graph?.root ?? "brain") == "brain" }

    var isSettled: Bool {
        abs(camX - targetX) < 1e-3 && abs(camY - targetY) < 1e-3
            && abs(camZoom - targetZoom) < 1e-3 && abs(levelAlpha - targetAlpha) < 1e-3
            && abs(mx) < 1e-3 && abs(my) < 1e-3 && pointer == nil
    }

    // MARK: - Loading and levels

    func load(root: String) {
        pending?.cancel()
        pending = Task { await fetch(root: root) }
    }

    func reload() {
        guard let root = graph?.root else { return }
        pending?.cancel()
        pending = Task {
            guard let fresh = try? await client.fetchBrainGraph(root: root) else { return }
            guard !Task.isCancelled else { return }
            applyGraph(fresh)
        }
    }

    /// Zooms into a node at this level, then swaps to its own graph.
    func enter(_ node: BrainNode, onRoot: @escaping (String) -> Void) {
        guard node.hasChildren || node.kind != "capture" else { return }
        let root = node.kind == "space" ? "space:\(node.space)" : node.id
        targetX = node.x
        targetY = node.y
        targetZoom = 2.4
        targetAlpha = 0
        pending?.cancel()
        pending = Task {
            try? await Task.sleep(for: .milliseconds(Motion.reduceMotion ? 0 : 320))
            guard !Task.isCancelled else { return }
            onRoot(root)
        }
    }

    private func fetch(root: String) async {
        loading = true
        defer { loading = false }
        guard let fresh = try? await client.fetchBrainGraph(root: root) else { return }
        guard !Task.isCancelled else { return }
        let previousRoot = graph?.root
        let goingUp = previousRoot.map { root.count < $0.count || root == "brain" } ?? false
        // Arrive: when stepping in, start slightly zoomed out and settle; when stepping out,
        // start zoomed on the area we came from and pull back.
        if goingUp, let prev = previousRoot,
            let from = fresh.nodes.first(where: { "space:\($0.space)" == prev && $0.kind == "space" || $0.id == prev })
        {
            camX = from.x
            camY = from.y
            camZoom = 2.4
        } else {
            camX = 0
            camY = 0
            camZoom = previousRoot == nil ? 1 : 0.82
        }
        levelAlpha = previousRoot == nil ? 1 : 0
        targetX = 0
        targetY = 0
        targetZoom = 1
        targetAlpha = 1
        hoveredArea = nil
        hoveredNode = nil
        applyGraph(fresh)
    }

    private func applyGraph(_ g: BrainGraph) {
        note(g)
        captures = g.nodes.filter(\.isCapture)
        areas = g.nodes.filter { !$0.isCapture && $0.itemCount > 0 }
        nodesByID = Dictionary(g.nodes.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var areaMap: [String: String] = [:]
        areaMap.reserveCapacity(g.nodes.count)
        for n in g.nodes {
            if let key = Self.areaKey(n, root: g.root) {
                areaMap[n.id] = key
            }
        }
        nodeArea = areaMap
        graph = g
    }

    private func note(_ g: BrainGraph) {
        let now = Date()
        let isNewLevel = knownRoot != g.root
        knownRoot = g.root
        for n in g.nodes where firstSeen[n.id] == nil {
            // Existing nodes on first load appear at once; nodes that arrive later ripple in.
            firstSeen[n.id] = isNewLevel ? .distantPast : now
        }
    }

    func appearedAt(_ id: String) -> Date { firstSeen[id] ?? .distantPast }

    // MARK: - Frame

    struct Projection {
        let center: CGPoint
        let radius: CGFloat
        let yaw: Double
        let pitch: Double
        let camX: Double, camY: Double, camZoom: Double

        func project(_ x: Double, _ y: Double, _ z: Double) -> (CGPoint, CGFloat, Double) {
            let px = (x - camX)
            let py = (y - camY)
            let pz = z
            let cy = cos(yaw)
            let sy = sin(yaw)
            let x1 = px * cy + pz * sy
            let z1 = -px * sy + pz * cy
            let cp = cos(pitch)
            let sp = sin(pitch)
            let y1 = py * cp - z1 * sp
            let z2 = py * sp + z1 * cp
            let k = 1 / (1 + z2 * 0.3)
            let s = Double(radius) * camZoom * k
            return (CGPoint(x: center.x + x1 * s, y: center.y - y1 * s), CGFloat(k), z2)
        }
    }

    /// Advances the camera and returns this frame's projection.
    func step(size: CGSize, at now: Date) -> Projection {
        let dt = min(0.05, max(0, now.timeIntervalSince(lastFrame)))
        lastFrame = now
        let reduce = Motion.reduceMotion
        // Exponential ease, about 10% per 60fps frame as in the growth prototype.
        let e = reduce ? 1 : 1 - pow(0.9, dt * 60)
        camX += (targetX - camX) * e
        camY += (targetY - camY) * e
        camZoom += (targetZoom - camZoom) * e
        levelAlpha += (targetAlpha - levelAlpha) * (reduce ? 1 : 1 - pow(0.82, dt * 60))

        var tmx = 0.0
        var tmy = 0.0
        if let p = pointer, !reduce, size.width > 0 {
            tmx = Double((p.x - size.width / 2) / (size.width / 2))
            tmy = Double((p.y - size.height / 2) / (size.height / 2))
        }
        mx += (tmx - mx) * 0.08 * dt * 60
        my += (tmy - my) * 0.08 * dt * 60
        let wobble = reduce ? 0 : sin(now.timeIntervalSinceReferenceDate / 4.2) * 0.035
        return Projection(
            center: CGPoint(x: size.width / 2, y: size.height / 2 + 8),
            radius: min(size.width * 0.40, size.height * 0.40),
            yaw: mx * 0.14 + wobble, pitch: my * 0.08,
            camX: camX, camY: camY, camZoom: camZoom
        )
    }

    func store(projected: [String: (CGPoint, CGFloat)], labels: [String: CGRect]) {
        self.projected = projected.mapValues { (point: $0.0, radius: $0.1) }
        areaLabels = labels
    }

    // MARK: - Hit testing

    /// The node under the pointer: a dot within 10pt, else an area label.
    func hit(_ p: CGPoint) -> (node: String?, area: String?) {
        var best: (String, CGFloat)?
        for (id, v) in projected {
            let d = hypot(v.point.x - p.x, v.point.y - p.y)
            if d < max(10, v.radius + 4), d < (best?.1 ?? .infinity) { best = (id, d) }
        }
        if let best {
            return (best.0, nodeArea[best.0])
        }
        if let label = areaLabels.first(where: { $0.value.insetBy(dx: -8, dy: -6).contains(p) }) { return (nil, label.key) }
        return (nil, nil)
    }

    /// At the root an area is a space; inside a space it is a group.
    func areaKey(_ n: BrainNode) -> String? {
        guard let root = graph?.root else { return nil }
        return Self.areaKey(n, root: root)
    }

    private static func areaKey(_ n: BrainNode, root: String) -> String? {
        if root == "brain" { return "space:\(n.space)" }
        if n.kind == "group" { return n.id }
        if let group = n.group { return "group:\(n.space)/\(group)" }
        return nil
    }
}
