import AppKit
import SwiftUI

/// Brain: a partial-3D point cloud. No free rotation: the view only drifts a little and
/// leans with the pointer. Click or pinch an area to go in; Esc steps back one level.
struct BrainView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @StateObject private var scene: BrainScene
    @State private var magnify: CGFloat = 1
    @State private var organizing = false
    @FocusState private var focused: Bool

    init(app: AppModel, client: DaemonClient) {
        self.app = app
        self.client = client
        _scene = StateObject(wrappedValue: BrainScene(client: client))
    }

    var body: some View {
        GeometryReader { geo in
            ZStack(alignment: .topLeading) {
                let paused = scene.graph == nil || scene.graph?.totalCaptures == 0 || (Motion.reduceMotion && scene.isSettled)
                TimelineView(.animation(paused: paused)) { timeline in
                    Canvas { context, size in
                        draw(&context, size: size, now: timeline.date)
                    }
                }
                .contentShape(Rectangle())
                .onContinuousHover { phase in
                    switch phase {
                    case .active(let p):
                        scene.pointer = p
                        let hit = scene.hit(p)
                        if scene.hoveredNode != hit.node { scene.hoveredNode = hit.node }
                        if scene.hoveredArea != hit.area { scene.hoveredArea = hit.area }
                        if hit.node != nil || hit.area != nil { NSCursor.pointingHand.set() } else { NSCursor.arrow.set() }
                    case .ended:
                        scene.pointer = nil
                        scene.hoveredNode = nil
                        scene.hoveredArea = nil
                        NSCursor.arrow.set()
                    }
                }
                .onTapGesture { location in click(at: location) }
                .gesture(MagnifyGesture().onChanged { magnify = $0.magnification }.onEnded { _ in pinchEnded() })

                header
                if let card = popover(in: geo.size) { card }
                hints
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                    .padding(.bottom, 13)
                if let g = scene.graph, g.totalCaptures == 0 { emptyState }
            }
        }
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onKeyPress(.escape) {
            guard !scene.isRoot, let crumbs = scene.graph?.breadcrumbs, crumbs.count >= 2 else { return .ignored }
            app.brainRoot = crumbs[crumbs.count - 2].root
            return .handled
        }
        .onAppear {
            focused = true
            scene.load(root: app.brainRoot)
        }
        .onChange(of: app.brainRoot) { _, root in scene.load(root: root) }
        .onChange(of: client.revision) { scene.reload() }
    }

    // MARK: - Drawing

    private func draw(_ ctx: inout GraphicsContext, size: CGSize, now: Date) {
        guard let g = scene.graph else { return }
        let proj = scene.step(size: size, at: now)
        let alpha = scene.levelAlpha
        let captures = scene.captures
        let areas = scene.areas
        let n = max(8, g.totalCaptures)
        // Dots are big while the brain is young and shrink as it fills in.
        let growth = min(1, log(Double(n) / 8) / log(2000.0 / 8))
        let baseR = max(1.3, 4.4 - growth * 3.2)
        let hoverArea = scene.hoveredArea

        var points: [String: (CGPoint, CGFloat)] = [:]
        points.reserveCapacity(captures.count)
        var placed: [String: (CGPoint, CGFloat, Double)] = [:]
        placed.reserveCapacity(g.nodes.count + g.crossAreaAnchors.count)
        for node in g.nodes {
            placed[node.id] = proj.project(node.x, node.y, node.z)
        }
        // Include cross-area anchors in `placed` (clamped to the canvas edge) so zoomed-in
        // cross-area edges actually render to their edge anchor instead of being skipped.
        let anchorInset: CGFloat = 40
        var anchorPositions: [(CrossAreaAnchor, CGPoint)] = []
        anchorPositions.reserveCapacity(g.crossAreaAnchors.count)
        for anchor in g.crossAreaAnchors {
            let p = proj.project(anchor.x, anchor.y, anchor.z)
            let clamped = CGPoint(
                x: min(size.width - anchorInset, max(anchorInset, p.0.x)),
                y: min(size.height - 54, max(52, p.0.y))
            )
            anchorPositions.append((anchor, clamped))
            placed["space:\(anchor.space)"] = (clamped, p.1, p.2)
        }

        // Links: thin hairlines; across areas a little stronger.
        let nodeArea = scene.nodeArea
        for edge in g.edges {
            guard let a = placed[edge.source], let b = placed[edge.target] else { continue }
            let betweenAreas = edge.source.hasPrefix("space:") && edge.target.hasPrefix("space:")
            // At rest only area-to-area links show. Links between saves appear for what is hovered.
            let touchesHover =
                scene.hoveredNode.map { $0 == edge.source || $0 == edge.target } ?? false
                || hoverArea.map { nodeArea[edge.source] == $0 || nodeArea[edge.target] == $0 } ?? false
            if g.root == "brain", !betweenAreas, !touchesHover { continue }
            var path = Path()
            path.move(to: a.0)
            let mid = CGPoint(x: (a.0.x + b.0.x) / 2, y: (a.0.y + b.0.y) / 2)
            let bend = CGPoint(x: mid.x + (proj.center.x - mid.x) * 0.18, y: mid.y + (proj.center.y - mid.y) * 0.18)
            path.addQuadCurve(to: b.0, control: bend)
            let opacity = betweenAreas ? 0.14 : (touchesHover ? 0.3 : 0.08)
            ctx.stroke(path, with: .color(Palette.text.opacity(opacity * alpha)), lineWidth: 1)
        }

        // Group outlines inside an area.
        for group in areas where group.kind == "group" {
            guard let p = placed[group.id] else { continue }
            let r = CGFloat(proj.radius * proj.camZoom) * CGFloat(0.12 + 0.18 * sqrt(min(1, Double(group.itemCount) / 60))) * p.1
            let on = hoverArea == group.id
            ctx.stroke(
                Path(ellipseIn: CGRect(x: p.0.x - r, y: p.0.y - r, width: r * 2, height: r * 2)),
                with: .color(Palette.text.opacity((on ? 0.3 : 0.16) * alpha)), lineWidth: 1)
        }

        // Dots, far to near.
        let sorted = captures.sorted { (placed[$0.id]?.2 ?? 0) > (placed[$1.id]?.2 ?? 0) }
        for node in sorted {
            guard let p = placed[node.id] else { continue }
            let area = scene.areaKey(node)
            let dim = hoverArea != nil && area != hoverArea
            let hovered = scene.hoveredNode == node.id
            let agent = node.agentReads > 0
            let since = now.timeIntervalSince(scene.appearedAt(node.id))
            let landing = since < 0.9 ? min(1, since / 0.46) : 1
            let r = CGFloat(baseR * (0.65 + 0.7 * node.maturity)) * p.1 * CGFloat(landing) * (hovered ? 1.5 : 1)
            let depthFade = 0.55 + 0.45 * (1 - (p.2 + 1) / 2)
            var opacity = (0.28 + 0.6 * node.maturity) * depthFade
            if dim { opacity *= 0.35 }
            if hovered { opacity = 1 }
            let color = agent ? Palette.accent : Palette.text
            ctx.fill(
                Path(ellipseIn: CGRect(x: p.0.x - r, y: p.0.y - r, width: r * 2, height: r * 2)),
                with: .color(color.opacity(opacity * alpha)))
            if agent {
                let rr = r + 5
                ctx.stroke(
                    Path(ellipseIn: CGRect(x: p.0.x - rr, y: p.0.y - rr, width: rr * 2, height: rr * 2)),
                    with: .color(Palette.accent.opacity(0.45 * alpha)), lineWidth: 1)
            }
            // A new save lands with a ripple in its area's colour.
            if since < 0.9, !Motion.reduceMotion {
                let q = since / 0.76
                let rr = 7 + 35 * CGFloat(1 - pow(1 - q, 3))
                ctx.stroke(
                    Path(ellipseIn: CGRect(x: p.0.x - rr, y: p.0.y - rr, width: rr * 2, height: rr * 2)),
                    with: .color(Palette.area(node.space).opacity(0.8 * max(0, 1 - q))), lineWidth: 1.5)
            }
            points[node.id] = (p.0, r)
        }

        // Area and group labels: "Video Editing  6".
        var labels: [String: CGRect] = [:]
        for area in areas {
            guard let p = placed[area.id] else { continue }
            let on = hoverArea == area.id
            let name = Text(area.label).font(Typeface.geist(12.5, weight: 500)).foregroundColor(on ? Palette.text : Palette.text2)
            let count = Text("  \(area.itemCount)").font(Typeface.geist(12.5)).foregroundColor(Palette.text3)
            let resolved = ctx.resolve(name + count)
            let sz = resolved.measure(in: CGSize(width: 400, height: 40))
            var at = p.0
            if area.kind == "group" {
                let r = CGFloat(proj.radius * proj.camZoom) * CGFloat(0.12 + 0.18 * sqrt(min(1, Double(area.itemCount) / 60))) * p.1
                at.y -= r + sz.height / 2 + 6
            }
            let rect = CGRect(x: at.x - sz.width / 2, y: at.y - sz.height / 2, width: sz.width, height: sz.height)
            var halo = ctx
            halo.opacity = alpha
            let haloText = ctx.resolve(
                Text(area.label + "  \(area.itemCount)").font(Typeface.geist(12.5, weight: 500)).foregroundColor(Palette.ground))
            for dx in [-1.5, 0, 1.5] {
                for dy in [-1.5, 0, 1.5] where dx != 0 || dy != 0 {
                    halo.draw(haloText, in: rect.offsetBy(dx: dx, dy: dy))
                }
            }
            halo.draw(resolved, in: rect)
            labels[area.id] = rect
        }

        // Areas linked from outside, pinned to the edge they lie toward.
        for (anchor, clamped) in anchorPositions {
            let text = ctx.resolve(Text("\(anchor.label) \u{2197}").font(Typeface.geist(11.5, weight: 500)).foregroundColor(Palette.text3))
            var a = ctx
            a.opacity = alpha
            a.draw(text, at: clamped)
        }

        scene.store(projected: points, labels: labels)
    }

    // MARK: - Overlays

    private var header: some View {
        HStack(alignment: .firstTextBaseline) {
            HStack(spacing: 6) {
                let crumbs = scene.graph?.breadcrumbs ?? []
                ForEach(Array(crumbs.enumerated()), id: \.element) { index, crumb in
                    if index > 0 { IconView(.right, size: 12).foregroundStyle(Palette.text3) }
                    Button {
                        app.brainRoot = crumb.root
                    } label: {
                        HStack(spacing: 6) {
                            if crumb.root.hasPrefix("space:") { Dot(color: Palette.area(String(crumb.root.dropFirst(6)))) }
                            Text(crumb.label).textStyle(.secondary, index == crumbs.count - 1 ? Palette.text : Palette.text2).fontWeight(
                                .medium)
                        }
                    }
                    .buttonStyle(PlainPressStyle())
                    .disabled(index == crumbs.count - 1)
                }
            }
            Spacer()
            HStack(spacing: 12) {
                Text(stats).textStyle(.secondary, Palette.text3)
                if let slug = organizableSpace {
                    Button {
                        organize(slug)
                    } label: {
                        Text(organizing ? "Organizing…" : "Organize")
                            .textStyle(.secondary, organizing ? Palette.text3 : Palette.text2)
                            .fontWeight(.medium)
                    }
                    .buttonStyle(PlainPressStyle())
                    .disabled(organizing)
                    .help("Group this area's loose saves by topic")
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.top, 13)
    }

    /// The area shown, when it is one auto-grouping works on (any area but Inbox).
    private var organizableSpace: String? {
        guard let root = scene.graph?.root, root.hasPrefix("space:") else { return nil }
        let slug = String(root.dropFirst("space:".count))
        return slug.isEmpty || slug == "inbox" ? nil : slug
    }

    private func organize(_ slug: String) {
        organizing = true
        Task {
            defer { organizing = false }
            do {
                let result = try await client.autoGroup(space: slug)
                let groups = result.groupsCreated.count
                if result.capturesAssigned == 0 || groups == 0 {
                    if client.status?.embeddingModel == nil {
                        app.show("Auto-grouping needs a local search index")
                    } else {
                        app.show("No new groups found")
                    }
                } else {
                    let saves = "\(result.capturesAssigned) \(result.capturesAssigned == 1 ? "save" : "saves")"
                    app.show("Organized \(saves) into \(groups) \(groups == 1 ? "group" : "groups")", dot: Palette.ok)
                }
                // `autoGroup` bumps `client.revision`, which reloads the graph.
            } catch {
                app.show("Couldn't organize. \(error.localizedDescription)")
            }
        }
    }

    private var stats: String {
        guard let g = scene.graph else { return "" }
        let saves = "\(g.totalCaptures.formatted()) \(g.totalCaptures == 1 ? "save" : "saves")"
        let areas = scene.areas.count
        if g.root == "brain" { return "\(saves) · \(areas) \(areas == 1 ? "area" : "areas")" }
        return areas > 0 ? "\(saves) · \(areas) \(areas == 1 ? "group" : "groups")" : saves
    }

    private var hints: some View {
        HStack(spacing: 18) {
            Text(scene.isRoot ? "Click an area to go in" : "Click a dot to open it")
            if !scene.isRoot {
                HStack(spacing: 6) {
                    Kbd("esc")
                    Text(scene.graph?.breadcrumbs.count == 2 ? "Back to brain" : "Back")
                }
            }
        }
        .textStyle(.label, Palette.text3)
        .fontWeight(.regular)
    }

    private var emptyState: some View {
        VStack(spacing: 6) {
            Text("Your brain starts here").textStyle(.heading)
            Text("Each save becomes a dot. The shape fills in as you save and use things.").textStyle(.body, Palette.text2)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    /// The card for the hovered dot or area (.pop).
    private func popover(in size: CGSize) -> AnyView? {
        if let id = scene.hoveredNode, let node = scene.nodesByID[id], let p = scene.projected[id] {
            return AnyView(NodeCard(node: node, app: app).position(cardPosition(near: p.point, in: size, width: 220, height: 110)))
        }
        if let key = scene.hoveredArea, let area = scene.nodesByID[key], let rect = scene.areaLabels[key] {
            return AnyView(
                AreaCard(area: area, captures: scene.captures.filter { scene.nodeArea[$0.id] == key }, app: app)
                    .position(cardPosition(near: CGPoint(x: rect.midX, y: rect.maxY), in: size, width: 180, height: 120)))
        }
        return nil
    }

    private func cardPosition(near p: CGPoint, in size: CGSize, width: CGFloat, height: CGFloat) -> CGPoint {
        var x = p.x + width / 2 + 16
        if x + width / 2 > size.width - 12 { x = p.x - width / 2 - 16 }
        let y = min(size.height - height / 2 - 40, max(height / 2 + 40, p.y + height / 2 + 8))
        return CGPoint(x: x, y: y)
    }

    // MARK: - Input

    private func click(at p: CGPoint) {
        let hit = scene.hit(p)
        if let id = hit.node, let node = scene.nodesByID[id] {
            if node.isCapture {
                app.reveal(captureID: node.id)
            } else {
                scene.enter(node) { app.brainRoot = $0 }
            }
            return
        }
        if let key = hit.area, let node = scene.nodesByID[key], node.hasChildren || node.itemCount > 0 {
            scene.enter(node) { app.brainRoot = $0 }
        }
    }

    private func pinchEnded() {
        defer { magnify = 1 }
        if magnify > 1.3, let key = scene.hoveredArea, let node = scene.nodesByID[key] {
            scene.enter(node) { app.brainRoot = $0 }
        } else if magnify < 0.8, let crumbs = scene.graph?.breadcrumbs, crumbs.count >= 2 {
            app.brainRoot = crumbs[crumbs.count - 2].root
        }
    }
}

private struct AreaCard: View {
    let area: BrainNode
    let captures: [BrainNode]
    let app: AppModel

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 7) {
                Dot(color: Palette.area(area.space))
                Text(area.label).textStyle(.bodyMedium)
            }
            .padding(.bottom, 6)
            row("Saves", area.itemCount)
            if area.groupCount > 0 { row("Groups", area.groupCount) }
            if area.kind == "space" { row("Connections", area.linkCount) }
            let reads = captures.reduce(0) { $0 + $1.agentReads }
            if reads > 0 {
                HStack(spacing: 6) {
                    Dot(color: Palette.accent)
                    Text("Agents read it \(reads) \(reads == 1 ? "time" : "times")").textStyle(.secondary, Palette.accent)
                }
                .padding(.top, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .hairline(.top)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 11)
        .frame(width: 180, alignment: .leading)
        .raisedSurface(radius: Radius.card)
        .allowsHitTesting(false)
    }

    private func row(_ k: String, _ v: Int) -> some View {
        HStack {
            Text(k).textStyle(.secondary, Palette.text2)
            Spacer()
            Text(v.formatted()).textStyle(.secondary).fontWeight(.medium)
        }
        .padding(.vertical, 2)
    }
}

private struct NodeCard: View {
    let node: BrainNode
    let app: AppModel

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                KindIcon(kind: LibraryKind(type: node.captureType ?? "note"), size: 13, color: Palette.text3)
                Text(
                    LibraryKind(type: node.captureType ?? "note").singular
                        + (node.space == "inbox" ? "" : " · " + app.spaceName(node.space))
                )
                .textStyle(.secondary, Palette.text3)
            }
            Text(node.label).textStyle(.bodyMedium).lineLimit(2).fixedSize(horizontal: false, vertical: true)
            if node.agentReads > 0 {
                HStack(spacing: 6) {
                    Dot(color: Palette.accent)
                    Text("Read by an agent").textStyle(.secondary, Palette.accent)
                }
                .padding(.top, 4)
            } else if node.linkCount > 0 {
                Text("\(node.linkCount) \(node.linkCount == 1 ? "connection" : "connections")").textStyle(.secondary, Palette.text2)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 11)
        .frame(width: 220, alignment: .leading)
        .raisedSurface(radius: Radius.card)
        .allowsHitTesting(false)
    }
}
