import AppKit
import SwiftUI
import UniformTypeIdentifiers

enum CaptureMetrics {
    static let width: CGFloat = 480
    /// Transparent room around the panel for its shadow.
    static let margin: CGFloat = 40
    static let markSize: CGFloat = 30
    /// Where the text starts: 16 padding + 30 mark + 11 gap.
    static let textInset: CGFloat = 57
}

/// The dot that flies from the end of the text into the mark on save.
struct FlyingDot: Equatable {
    let start: Date
    let from: CGPoint
    let to: CGPoint
    let duration: Double
    let color: Color
}

/// Presentation state the controller drives.
@MainActor
final class CapturePresentation: ObservableObject {
    @Published var shown = false
    @Published var wipe = false
    @Published var fadeAttachments = false
    @Published var fly: FlyingDot?
    @Published var nopeStart = Date.distantPast {
        didSet {
            isNoping = true
            nopeIdleTask?.cancel()
            nopeIdleTask = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(300))
                guard !Task.isCancelled, let self else { return }
                self.isNoping = false
            }
        }
    }
    @Published private(set) var isNoping = false
    private var nopeIdleTask: Task<Void, Never>?
}

struct CaptureView: View {
    @ObservedObject var model: CaptureModel
    @ObservedObject var presentation: CapturePresentation
    @ObservedObject var mark: MarkAnimator
    let app: AppModel
    var choose: (HandoffTarget) -> Void = { _ in }
    var notNow: () -> Void = {}

    @FocusState private var focused: Bool
    @State private var placeholderIndex = 0
    private let placeholders = ["What’s on your mind?", "Paste a link", "Drop a screenshot"]

    init(
        model: CaptureModel, presentation: CapturePresentation, app: AppModel, choose: @escaping (HandoffTarget) -> Void,
        notNow: @escaping () -> Void
    ) {
        self.model = model
        self.presentation = presentation
        self.mark = model.mark
        self.app = app
        self.choose = choose
        self.notNow = notNow
    }

    var body: some View {
        let reduce = Motion.reduceMotion
        VStack(spacing: 0) {
            panel
                .scaleEffect(presentation.shown || reduce ? 1 : 0.97, anchor: .top)
                .offset(y: presentation.shown || reduce ? 0 : 6)
                .animation(.timingCurve(0.32, 0.72, 0, 1, duration: 0.18), value: presentation.shown)
                .opacity(presentation.shown ? 1 : 0)
                .animation(.easeOut(duration: 0.12), value: presentation.shown)
            Spacer(minLength: 0)
        }
        .padding(CaptureMetrics.margin)
        .frame(width: CaptureMetrics.width + CaptureMetrics.margin * 2)
        .task(id: presentation.shown && model.isEmpty && model.view == .compose) {
            guard presentation.shown, model.isEmpty, model.view == .compose else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2.8))
                guard !Task.isCancelled else { return }
                withAnimation(.timingCurve(0.19, 1, 0.22, 1, duration: 0.22)) {
                    placeholderIndex = (placeholderIndex + 1) % placeholders.count
                }
            }
        }
        .onChange(of: presentation.shown) { _, shown in
            if shown { DispatchQueue.main.async { focused = true } }
        }
    }

    private var panel: some View {
        ZStack(alignment: .topLeading) {
            VStack(spacing: 0) {
                switch model.view {
                case .compose: compose
                case .ask(let slug, _): askAfter(slug)
                }
            }
            .frame(width: CaptureMetrics.width)
            .animation(.timingCurve(0.25, 1, 0.5, 1, duration: 0.28), value: model.view)
            .background {
                RoundedRectangle(cornerRadius: Radius.box, style: .continuous)
                    .fill(Palette.panel)
                    .overlay(RoundedRectangle(cornerRadius: Radius.box, style: .continuous).strokeBorder(Palette.line2, lineWidth: 1))
                    .shadow(color: Palette.dynamic(dark: (0, 0.3), light: (0, 0.08)), radius: 3, y: 2)
                    .shadow(color: Palette.dynamic(dark: (0, 0.7), light: (0, 0.32)), radius: 30, y: 24)
            }
            .onDrop(of: DropCapture.acceptedTypes, isTargeted: nil) { providers in
                DropCapture.context(from: providers) { model.apply($0, origin: .user) }
            }

            if let fly = presentation.fly {
                TimelineView(.animation) { timeline in
                    let s = flyState(fly, at: timeline.date)
                    Circle().fill(fly.color)
                        .frame(width: 10, height: 10)
                        .scaleEffect(s.scale)
                        .opacity(s.opacity)
                        .position(s.point)
                }
                .frame(width: CaptureMetrics.width, height: 120, alignment: .topLeading)
                .allowsHitTesting(false)
            }
        }
    }

    // MARK: - Compose

    private var compose: some View {
        VStack(spacing: 0) {
            HStack(alignment: .top, spacing: 11) {
                markView
                field.padding(.top, 3)
            }
            .padding(.horizontal, 16)
            .padding(.top, 14)
            .padding(.bottom, 13)

            if model.link != nil || model.image != nil || model.highlight != nil {
                tray
                    .padding(.leading, CaptureMetrics.textInset)
                    .padding(.trailing, 16)
                    .padding(.bottom, 13)
                    .opacity(presentation.fadeAttachments ? 0 : 1)
                    .scaleEffect(presentation.fadeAttachments ? 0.96 : 1)
                    .animation(.easeOut(duration: 0.2), value: presentation.fadeAttachments)
                    .transition(.opacity.combined(with: .scale(scale: 0.95, anchor: .topLeading)))
            }

            footer
        }
        .animation(.timingCurve(0.25, 1, 0.5, 1, duration: 0.26), value: model.link == nil && model.image == nil && model.highlight == nil)
    }

    private var markView: some View {
        let needsTicks =
            presentation.shown && !Motion.reduceMotion
            && (model.isEmpty || mark.isAnimating || presentation.isNoping)
        return TimelineView(.animation(paused: !needsTicks)) { timeline in
            let t = timeline.date
            let breathing = model.isEmpty && !Motion.reduceMotion
            let breathe = breathing ? 1 + 0.2 * (1 - cos(2 * .pi * t.timeIntervalSinceReferenceDate / 2.6)) / 2 : 1
            OrbitMark(
                size: CaptureMetrics.markSize,
                rotation: .degrees(mark.rotation(at: t)),
                pulses: (0..<6).map { mark.pulse($0, at: t) },
                coreColor: mark.coreTint ?? Palette.accent,
                coreScale: CGFloat(breathe)
            )
            .scaleEffect(mark.markScale(at: t))
            .offset(x: nope(at: t))
            .animation(.easeOut(duration: 0.3), value: mark.coreTint)
        }
    }

    private func nope(at t: Date) -> CGFloat {
        let dt = t.timeIntervalSince(presentation.nopeStart)
        guard dt >= 0, dt < 0.26 else { return 0 }
        let p = dt / 0.26
        let keys: [(Double, CGFloat)] = [(0, 0), (0.25, -4), (0.5, 4), (0.75, -2), (1, 0)]
        for i in 1..<keys.count where p <= keys[i].0 {
            let (p0, v0) = keys[i - 1]
            let (p1, v1) = keys[i]
            return v0 + (v1 - v0) * CGFloat((p - p0) / (p1 - p0))
        }
        return 0
    }

    private var field: some View {
        ZStack(alignment: .topLeading) {
            if model.text.isEmpty {
                Text(model.link != nil || model.image != nil ? "Add a note" : placeholders[placeholderIndex])
                    .id(model.link != nil || model.image != nil ? "note" : placeholders[placeholderIndex])
                    .textStyle(.captureInput, Palette.text3)
                    .transition(
                        .asymmetric(
                            insertion: .offset(y: 7).combined(with: .opacity),
                            removal: .offset(y: -7).combined(with: .opacity)
                        )
                    )
                    .allowsHitTesting(false)
            }
            TextField("", text: $model.text, axis: .vertical)
                .textFieldStyle(.plain)
                .font(TextStyle.captureInput.font)
                .tracking(TextStyle.captureInput.tracking)
                .foregroundStyle(Palette.text)
                .tint(Palette.accent)
                .lineLimit(1...8)
                .focused($focused)
                .mask(alignment: .leading) {
                    GeometryReader { geo in
                        Rectangle().frame(width: presentation.wipe ? 0 : geo.size.width)
                    }
                }
                .opacity(presentation.wipe ? 0.5 : 1)
                .animation(.timingCurve(0.645, 0.045, 0.355, 1, duration: 0.3), value: presentation.wipe)
        }
        .frame(minHeight: 24, alignment: .topLeading)
        .clipped()
    }

    // MARK: - Tray

    private var tray: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let link = model.link {
                LinkCardView(card: link) {
                    model.removeLink()
                    focused = true
                }
            }
            if let image = model.image {
                ImageCardView(card: image) {
                    model.removeImage()
                    focused = true
                }
            }
            if let quote = model.highlight {
                HighlightCardView(quote: quote) {
                    model.removeHighlight()
                    focused = true
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    // MARK: - Footer

    private var footer: some View {
        HStack(spacing: 14) {
            HStack(spacing: 6) {
                Kbd("↵")
                Text("Save")
            }
            HStack(spacing: 6) {
                Kbd("⌘ ↵")
                Text("Save and ask")
            }
            Spacer(minLength: 8)
            if let error = model.error {
                Text(error).textStyle(.secondary, Palette.areas[4]).lineLimit(1)
            } else {
                fileLabel
            }
        }
        .font(Typeface.geist(12))
        .foregroundStyle(Palette.text2)
        .padding(.horizontal, 16)
        .padding(.vertical, 9)
        .frame(minHeight: 38)
        .hairline(.top)
    }

    /// The last segment of a group path, as words: "storytelling/cold-open" reads "cold open".
    private static func groupLeaf(_ path: String) -> String? {
        let leaf = path.split(separator: "/").last.map { $0.replacingOccurrences(of: "-", with: " ") }
        return leaf?.isEmpty == false ? leaf : nil
    }

    private var fileLabel: some View {
        let (dot, text): (Color, Text) = {
            switch model.fileLabel {
            case .unknown: return (Palette.text3, Text("Engram will file it"))
            case .draftKept: return (Palette.text3, Text("Draft kept"))
            case .guess(let slug, let group):
                let area = Text("Filing under ") + Text(app.spaceName(slug)).foregroundColor(Palette.text).fontWeight(.medium)
                guard let leaf = group.flatMap(Self.groupLeaf) else { return (Palette.area(slug), area) }
                return (Palette.area(slug), area + Text(" · ") + Text(leaf).foregroundColor(Palette.text))
            case .saved(let slug):
                return (Palette.area(slug), Text("Saved to ") + Text(app.spaceName(slug)).foregroundColor(Palette.text).fontWeight(.medium))
            }
        }()
        return HStack(spacing: 6) {
            Dot(color: dot).animation(.easeOut(duration: 0.2), value: model.fileLabel)
            ZStack(alignment: .trailing) {
                text
                    .lineLimit(1)
                    .id(model.fileLabel.id)
                    .transition(
                        .asymmetric(
                            insertion: .offset(y: 7).combined(with: .opacity),
                            removal: .offset(y: -7).combined(with: .opacity)
                        ))
            }
            .animation(.timingCurve(0.19, 1, 0.22, 1, duration: 0.22), value: model.fileLabel)
            .clipped()
        }
    }

    // MARK: - Save and ask

    private func askAfter(_ slug: String) -> some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 13) {
                HStack(spacing: 8) {
                    Dot(color: Palette.area(slug))
                    (Text("Saved to ") + Text(app.spaceName(slug)).foregroundColor(Palette.text) + Text(". Hand it to an agent?"))
                        .font(Typeface.bricolage(15, weight: 500))
                        .tracking(-0.3)
                        .foregroundStyle(Palette.text2)
                }
                HStack(spacing: 8) {
                    ForEach(Array(HandoffTarget.allCases.enumerated()), id: \.element) { index, target in
                        let preferred = app.handoffTarget ?? .claudeCode
                        AgentChoice(
                            target: target, number: index + 1, primary: target == preferred && model.handoffChoice == nil,
                            selected: model.handoffChoice == target, dimmed: model.handoffChoice != nil && model.handoffChoice != target
                        ) {
                            choose(target)
                        }
                        .transition(.offset(y: 6).combined(with: .opacity))
                    }
                }
            }
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)

            HStack(spacing: 14) {
                Button(action: notNow) {
                    HStack(spacing: 6) {
                        Kbd("esc")
                        Text("Not now")
                    }
                }
                .buttonStyle(PlainPressStyle())
                Spacer()
                if let result = model.handoffResult {
                    Text(result).textStyle(.secondary, Palette.ok).fontWeight(.medium)
                        .transition(.offset(y: 7).combined(with: .opacity))
                }
            }
            .font(Typeface.geist(12))
            .foregroundStyle(Palette.text2)
            .padding(.horizontal, 16)
            .padding(.vertical, 9)
            .frame(minHeight: 38)
            .hairline(.top)
            .animation(.timingCurve(0.19, 1, 0.22, 1, duration: 0.22), value: model.handoffResult)
        }
        .transition(.opacity)
    }

    // MARK: - Fly

    private struct FlyFrame {
        let point: CGPoint
        let scale: CGFloat
        let opacity: Double
    }

    /// The prototype's path: x eases in-out the whole way; y holds, lifts 16pt over the mark, then drops in.
    private func flyState(_ fly: FlyingDot, at t: Date) -> FlyFrame {
        let p = min(1, max(0, t.timeIntervalSince(fly.start) / fly.duration))
        let ex = cubic(p, 0.645, 0.045, 0.355, 1)
        let x = fly.from.x + (fly.to.x - fly.from.x) * ex
        let up = min(fly.from.y, fly.to.y) - 16
        let y: CGFloat
        let scale: CGFloat
        if p < 0.5 {
            y = fly.from.y
            scale = p < 0.12 ? 0.5 + 0.5 * CGFloat(p / 0.12) : 1
        } else if p < 0.78 {
            let q = cubic((p - 0.5) / 0.28, 0.2, 0.7, 0.4, 1)
            y = fly.from.y + (up - fly.from.y) * q
            scale = 1 + 0.15 * q
        } else {
            let q = cubic((p - 0.78) / 0.22, 0.5, 0, 0.8, 0.5)
            y = up + (fly.to.y - up) * q
            scale = 1.15 - 0.35 * q
        }
        return FlyFrame(point: CGPoint(x: x, y: y), scale: scale, opacity: p < 0.12 ? p / 0.12 : (p >= 1 ? 0 : 1))
    }

    /// Solves a CSS cubic-bezier for y at progress x.
    private func cubic(_ x: Double, _ x1: Double, _ y1: Double, _ x2: Double, _ y2: Double) -> CGFloat {
        var t = x
        for _ in 0..<8 {
            let cx = 3 * x1 * t * (1 - t) * (1 - t) + 3 * x2 * t * t * (1 - t) + t * t * t - x
            let dx = 3 * x1 * (1 - t) * (1 - t) + 6 * (x2 - x1) * t * (1 - t) + 3 * (1 - x2) * t * t
            if abs(dx) < 1e-6 { break }
            t -= cx / dx
            t = min(1, max(0, t))
        }
        return CGFloat(3 * y1 * t * (1 - t) * (1 - t) + 3 * y2 * t * t * (1 - t) + t * t * t)
    }
}

private struct AgentChoice: View {
    let target: HandoffTarget
    let number: Int
    let primary: Bool
    let selected: Bool
    let dimmed: Bool
    let action: () -> Void

    var body: some View {
        let filled = primary || selected
        Button(action: action) {
            HStack(spacing: 8) {
                Text(target.name).font(Typeface.geist(13, weight: 500))
                Text("\(number)")
                    .font(Typeface.geist(11, weight: 500))
                    .foregroundStyle(filled ? Color.white : Palette.text2)
                    .padding(.horizontal, 5).padding(.vertical, 1)
                    .background(RoundedRectangle(cornerRadius: Radius.kbd).fill(filled ? Color.white.opacity(0.2) : Palette.raised))
            }
            .foregroundStyle(filled ? Color.white : Palette.text)
            .padding(.leading, 13).padding(.trailing, 9)
            .frame(height: 32)
            .background {
                RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                    .fill(filled ? Palette.accent : .clear)
                    .overlay(
                        RoundedRectangle(cornerRadius: Radius.control, style: .continuous).strokeBorder(
                            filled ? .clear : Palette.line2, lineWidth: 1))
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(PressScaleStyle())
        .opacity(dimmed ? 0.35 : 1)
        .animation(.easeOut(duration: 0.2), value: dimmed)
    }
}

struct PressScaleStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.97 : 1)
            .animation(.timingCurve(0.25, 0.46, 0.45, 0.94, duration: 0.15), value: configuration.isPressed)
    }
}

// MARK: - Attachment cards

/// A link that unfurls (.lk): a skeleton, then the title and a short description.
private struct LinkCardView: View {
    let card: CaptureLinkCard
    let onRemove: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            IconView(isVideo ? .video : .globe, size: 15)
                .foregroundStyle(Palette.text2)
                .frame(width: 30, height: 30)
                .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(Palette.raised))
            if card.loading {
                VStack(alignment: .leading, spacing: 0) {
                    Skeleton(width: 150)
                    Skeleton(width: 96)
                }
                .transition(.opacity)
            } else {
                VStack(alignment: .leading, spacing: 1) {
                    Text(title)
                        .font(Typeface.geist(13, weight: 500)).foregroundStyle(Palette.text).lineLimit(1)
                    Text(detail).font(Typeface.geist(11.5)).foregroundStyle(Palette.text3).lineLimit(1)
                }
                .transition(.opacity)
            }
            AttachmentRemoveButton(label: "Remove link", action: onRemove)
        }
        .padding(.leading, 8).padding(.trailing, 7).padding(.vertical, 7)
        .ringed(Palette.ground, radius: Radius.control)
    }

    private var isVideo: Bool {
        let type =
            card.preview?.captureType
            ?? card.page?.captureTypeHint
            ?? (PageExtractor.isYouTubeWatchURL(card.url) ? CaptureKind.video.apiValue : "link")
        return LibraryKind(type: type) == .videos
    }

    private var title: String {
        card.preview?.title ?? card.page?.title ?? card.initialTitle ?? Format.host(card.url) ?? card.url
    }

    private var detail: String {
        var parts: [String] = []
        if let d = card.preview?.domain ?? Format.host(card.url) { parts.append(d) }
        if let s = card.preview?.durationSecs { parts.append(Format.duration(s)) }
        if let w = card.page?.wordCount, w > 200 { parts.append(Format.readingTime(words: w)) }
        if card.preview?.alreadySavedID != nil { parts.append("already saved") }
        return parts.joined(separator: " · ")
    }
}

private struct ImageCardView: View {
    let card: CaptureImageCard
    let onRemove: () -> Void
    @State private var popped = false

    var body: some View {
        HStack(spacing: 10) {
            Group {
                if let image = card.thumbnail {
                    Image(nsImage: image).resizable().aspectRatio(contentMode: .fill)
                } else {
                    Palette.raised
                }
            }
            .frame(width: 44, height: 32)
            .clipShape(RoundedRectangle(cornerRadius: 5, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).strokeBorder(Palette.line2, lineWidth: 1))
            .shadow(color: .black.opacity(0.25), radius: 4, y: 3)
            .rotationEffect(.degrees(popped ? -3 : -9))
            .scaleEffect(popped ? 1 : 0.8)
            .onAppear {
                withAnimation(Motion.reduceMotion ? nil : .timingCurve(0.34, 1.45, 0.64, 1, duration: 0.34)) { popped = true }
            }
            if !card.ocrDone {
                VStack(alignment: .leading, spacing: 0) {
                    Skeleton(width: 130)
                    Skeleton(width: 80)
                }
            } else {
                VStack(alignment: .leading, spacing: 1) {
                    Text(card.ocrText?.split(separator: "\n").first.map(String.init) ?? card.source)
                        .font(Typeface.geist(13, weight: 500)).foregroundStyle(Palette.text).lineLimit(1)
                    Text(card.ocrText == nil ? "Screenshot" : "Screenshot · text read from the image")
                        .font(Typeface.geist(11.5)).foregroundStyle(Palette.text3).lineLimit(1)
                }
                .transition(.opacity)
            }
            AttachmentRemoveButton(label: "Remove image", action: onRemove)
        }
        .padding(.leading, 8).padding(.trailing, 7).padding(.vertical, 7)
        .ringed(Palette.ground, radius: Radius.control)
    }
}

private struct HighlightCardView: View {
    let quote: String
    let onRemove: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Rectangle().fill(Palette.line2).frame(width: 2)
            Text(quote).textStyle(.secondary, Palette.text2).lineLimit(3)
                .frame(maxWidth: .infinity, alignment: .leading)
            AttachmentRemoveButton(label: "Remove quote", action: onRemove)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.vertical, 2)
    }
}

private struct AttachmentRemoveButton: View {
    let label: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            IconView(.close, size: 11, lineWidth: 1.5)
                .foregroundStyle(hovering ? Palette.text : Palette.text3)
                .frame(width: 22, height: 22)
                .background(
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(hovering ? Palette.hover : .clear)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(PlainPressStyle())
        .fixedSize()
        .onHover { hovering = $0 }
        .animation(Motion.shift, value: hovering)
        .help(label)
        .accessibilityLabel(label)
    }
}

/// Shimmering placeholder line (.sk).
private struct Skeleton: View {
    let width: CGFloat
    var body: some View {
        TimelineView(.animation(paused: Motion.reduceMotion)) { timeline in
            let phase = timeline.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 1)
            RoundedRectangle(cornerRadius: 5)
                .fill(
                    LinearGradient(
                        stops: [
                            .init(color: Palette.raised, location: 0), .init(color: Palette.line2, location: 0.5),
                            .init(color: Palette.raised, location: 1),
                        ],
                        startPoint: UnitPoint(x: -1 + 2 * phase, y: 0), endPoint: UnitPoint(x: 0 + 2 * phase, y: 0)
                    )
                )
                .frame(width: width, height: 9)
                .padding(.vertical, 4)
        }
    }
}
