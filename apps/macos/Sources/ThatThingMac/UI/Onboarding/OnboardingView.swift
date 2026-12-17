import AppKit
import SwiftUI

struct OnboardingView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @StateObject private var model: OnboardingModel
    let finish: () -> Void

    @State private var forward = true

    static let stepCount = 6
    static let windowSize = NSSize(width: 780, height: 640)

    init(app: AppModel, client: DaemonClient, model: OnboardingModel? = nil, finish: @escaping () -> Void) {
        self.app = app
        self.client = client
        self.finish = finish
        _model = StateObject(wrappedValue: model ?? OnboardingModel(client: client))
    }

    var body: some View {
        ZStack {
            Palette.ground.ignoresSafeArea()
            Group {
                switch app.onboardingStep {
                case 0: WelcomeStep(next: next)
                case 1: VaultStep(client: client, next: next)
                case 2: AgentsStep(model: model.agents, client: client, next: next)
                case 3: ProfileStep(model: model.profile, draft: model.profile.draft, next: next)
                case 4: ProjectsStep(model: model.projects, next: next)
                case 5: SavesStep(model: model.saves, created: model.projects.created, next: next)
                case 6: TryStep(model: model.tryIt, client: client, projects: model.tryProjects, rules: model.agents, next: next)
                default: DoneStep(app: app, finish: finish)
                }
            }
            .id(app.onboardingStep)
            .transition(stepTransition)
        }
        .task(id: app.onboardingStep) {
            if app.onboardingStep >= 5 { await model.projects.loadExisting() }
        }
        .animation(Motion.reduceMotion ? nil : Motion.reveal, value: app.onboardingStep)
    }

    private var stepTransition: AnyTransition {
        guard !Motion.reduceMotion else { return .opacity }
        return .asymmetric(
            insertion: .opacity.combined(with: .offset(x: forward ? 24 : -24)),
            removal: .opacity.combined(with: .offset(x: forward ? -24 : 24))
        )
    }

    private func next() {
        forward = true
        app.onboardingStep = min(app.onboardingStep + 1, Self.stepCount + 1)
    }
}

struct StepFrame<Content: View, Action: View>: View {
    let step: Int
    var eyebrow: String? = nil
    let title: String
    let message: String
    /// Long bodies scroll inside the step while the footer stays put.
    var scrolls = true
    @ViewBuilder var content: () -> Content
    @ViewBuilder var action: () -> Action

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(eyebrow.map { "Step \(step) of \(OnboardingView.stepCount) · \($0)" } ?? "Step \(step) of \(OnboardingView.stepCount)")
                .textStyle(.secondary, Palette.text3)
                .padding(.bottom, 10)
            Text(title).textStyle(.cardTitle).padding(.bottom, 8)
            Text(message)
                .textStyle(.bodyLarge, Palette.text2)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 480, alignment: .leading)
            Group {
                if scrolls {
                    ScrollView {
                        content()
                            .frame(maxWidth: .infinity, alignment: .topLeading)
                            .padding(.trailing, 6)
                    }
                    .scrollIndicators(.automatic)
                } else {
                    content().frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                }
            }
            .frame(maxHeight: .infinity, alignment: .top)
            .padding(.top, 22)
            HStack(alignment: .center, spacing: 12) {
                ProgressDashes(current: step)
                Spacer()
                action()
            }
            .padding(.top, 16)
        }
        .padding(.horizontal, 40)
        .padding(.top, 52)
        .padding(.bottom, 28)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
}

private struct ProgressDashes: View {
    let current: Int
    var body: some View {
        HStack(spacing: 6) {
            ForEach(1...OnboardingView.stepCount, id: \.self) { i in
                Capsule()
                    .fill(i <= current ? Palette.text : Palette.line2)
                    .frame(width: 16, height: 3)
            }
        }
        .accessibilityElement()
        .accessibilityLabel(Text("Step \(current) of \(OnboardingView.stepCount)"))
    }
}

struct QuietLink: View {
    let title: String
    let action: () -> Void
    init(_ title: String, action: @escaping () -> Void) {
        self.title = title
        self.action = action
    }
    var body: some View {
        Button(action: action) { Text(title).textStyle(.body, Palette.text3) }
            .buttonStyle(PlainPressStyle())
    }
}

/// An accent text button, for inline links such as "See the lines".
struct InlineLink: View {
    let title: String
    let action: () -> Void
    init(_ title: String, action: @escaping () -> Void) {
        self.title = title
        self.action = action
    }
    var body: some View {
        Button(action: action) { Text(title).textStyle(.secondary, Palette.accent) }
            .buttonStyle(PlainPressStyle())
    }
}

struct PulsingDot: View {
    var color: Color = Palette.accent
    var still = false
    @State private var on = false

    var body: some View {
        Dot(color: color, size: 8)
            .scaleEffect(on ? 0.8 : 1)
            .opacity(on ? 0.25 : 1)
            .frame(width: 8, height: 14)
            .onAppear {
                guard !still, !Motion.reduceMotion else { return }
                withAnimation(.easeInOut(duration: 0.6).repeatForever(autoreverses: true)) { on = true }
            }
    }
}

/// A status line with a dot, for reading and waiting states.
struct LoadingLine: View {
    let text: String
    var still = false
    var body: some View {
        HStack(spacing: 10) {
            PulsingDot(color: still ? Palette.text3 : Palette.accent, still: still)
            Text(text).textStyle(.body, Palette.text2).fixedSize(horizontal: false, vertical: true)
        }
        .padding(.vertical, 12)
    }
}

struct Chip: View {
    let text: String
    var color: Color = Palette.text2
    var dot: Color? = nil
    var body: some View {
        HStack(spacing: 5) {
            if let dot { Dot(color: dot, size: 7) }
            Text(text).font(Typeface.geist(11, weight: 500)).foregroundStyle(color).lineLimit(1)
        }
        .padding(.horizontal, 7)
        .frame(height: 20)
        .background(RoundedRectangle(cornerRadius: Radius.chip, style: .continuous).fill(Palette.raised))
        .fixedSize()
    }
}

struct CheckBox: View {
    let isOn: Bool
    var body: some View {
        RoundedRectangle(cornerRadius: 4, style: .continuous)
            .fill(isOn ? Palette.accent : Palette.panel)
            .overlay {
                if isOn {
                    IconView(.check, size: 11, lineWidth: 2).foregroundStyle(Palette.onAccent)
                } else {
                    RoundedRectangle(cornerRadius: 4, style: .continuous).strokeBorder(Palette.line2, lineWidth: 1)
                }
            }
            .frame(width: 15, height: 15)
    }
}

/// A SettingRow with a switch and an optional inline link after the detail.
struct SwitchRow: View {
    let title: String
    let detail: String
    @Binding var isOn: Bool
    var link: (title: String, action: () -> Void)? = nil

    var body: some View {
        HStack(alignment: .center, spacing: 16) {
            VStack(alignment: .leading, spacing: 3) {
                Text(title).textStyle(.bodyLarge)
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(detail).textStyle(.secondary, Palette.text2).fixedSize(horizontal: false, vertical: true)
                    if let link { InlineLink(link.title, action: link.action) }
                }
            }
            Spacer(minLength: 12)
            Toggle("", isOn: $isOn)
                .toggleStyle(QuietToggleStyle())
                .accessibilityLabel(Text(title))
        }
        .padding(.vertical, 12)
        .frame(minHeight: 50)
        .hairline(.top)
    }
}

struct MonoCard: View {
    let text: String
    var body: some View {
        Text(text)
            .font(.system(size: 11.5, design: .monospaced))
            .lineSpacing(3)
            .foregroundStyle(Palette.text2)
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 16)
            .padding(.vertical, 14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .ringed(Palette.panel, radius: Radius.card, ring: Palette.line)
    }
}

struct Hint: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        Text(text).textStyle(.secondary, Palette.text3).fixedSize(horizontal: false, vertical: true)
    }
}

struct InlineError: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        Text(text).textStyle(.secondary, Palette.accent).fixedSize(horizontal: false, vertical: true)
    }
}

extension View {
    /// The single-line field look used across onboarding.
    func fieldBox(height: CGFloat = 30) -> some View {
        textFieldStyle(.plain)
            .textStyle(.body)
            .padding(.horizontal, 10)
            .frame(height: height)
            .ringed(Palette.panel, radius: 8, ring: Palette.line2)
    }
}

private struct WelcomeStep: View {
    let next: () -> Void
    private static let artwork: NSImage? = {
        let bundle = Bundle.main.bundleURL.pathExtension == "app" ? Bundle.main : Bundle.module
        guard let url = bundle.url(forResource: "lake", withExtension: "webp", subdirectory: "Artwork") else { return nil }
        return NSImage(contentsOf: url)
    }()

    var body: some View {
        HStack(spacing: 0) {
            VStack(spacing: 0) {
                ThatThingMark(size: 70)
                Text("That Thing").textStyle(.display).lineLimit(1).minimumScaleFactor(0.78).padding(.bottom, 8)
                Text("Save it now. Find it when it matters.")
                    .textStyle(.bodyLarge, Palette.text2)
                    .padding(.bottom, 28)
                Button("Begin", action: next)
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            if let artwork = Self.artwork {
                Color.clear
                    .frame(width: 298)
                    .frame(maxHeight: .infinity)
                    .overlay(alignment: .trailing) {
                        Image(nsImage: artwork).resizable().scaledToFill()
                    }
                    .clipped()
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
            }
        }
    }
}

private struct VaultStep: View {
    @ObservedObject var client: DaemonClient
    let next: () -> Void

    var body: some View {
        StepFrame(step: 1, title: "Where your brain lives", message: "Plain Markdown files on this Mac. Yours to open, move, or back up.") {
            SettingRow(title: displayPath, detail: detail) {
                Button("Show in Finder") {
                    guard let dir = client.status?.vaultDir, !dir.isEmpty else { return }
                    NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: dir)])
                }
                .buttonStyle(.outlineSmall)
            }
            .frame(maxWidth: 560)
        } action: {
            Button("Continue", action: next).buttonStyle(.primary).keyboardShortcut(.defaultAction)
        }
    }

    private var displayPath: String {
        Format.displayPath(client.status?.vaultDir ?? "~/ThatThing")
    }

    private var detail: String {
        guard let count = client.status?.captureCount else { return "Starting That Thing…" }
        return count == 0 ? "New folder · 0 files" : "\(count) saves already here"
    }
}
