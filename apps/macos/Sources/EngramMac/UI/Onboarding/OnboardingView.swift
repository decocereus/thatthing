import AppKit
import Combine
import SwiftUI

/// Welcome, then five steps: vault, first thought, permissions, agents, proof.
struct OnboardingView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    let delegate: AppDelegate
    let finish: () -> Void

    @State private var forward = true

    static let stepCount = 5

    var body: some View {
        ZStack {
            Palette.ground.ignoresSafeArea()
            Group {
                switch app.onboardingStep {
                case 0: WelcomeStep(next: next)
                case 1: VaultStep(client: client, next: next)
                case 2: FirstThoughtStep(app: app, client: client, next: next)
                case 3: PermissionsStep(next: next)
                case 4: AgentsStep(app: app, client: client, next: next)
                default: ProofStep(app: app, client: client, finish: finish)
                }
            }
            .id(app.onboardingStep)
            .transition(stepTransition)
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
        app.onboardingStep = min(app.onboardingStep + 1, Self.stepCount)
    }
}

// MARK: - Step frame

/// Shared layout: "Step N of 5", title, body, the step's content, then progress dashes and an action.
private struct StepFrame<Content: View, Action: View>: View {
    let step: Int
    var eyebrow: String? = nil
    let title: String
    let message: String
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
                .frame(maxWidth: 440, alignment: .leading)
            content()
                .padding(.top, 22)
            Spacer(minLength: 16)
            HStack(alignment: .center) {
                ProgressDashes(current: step)
                Spacer()
                action()
            }
        }
        .padding(.horizontal, 40)
        .padding(.top, 52)
        .padding(.bottom, 32)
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

private struct QuietLink: View {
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

// MARK: - Welcome

private struct WelcomeStep: View {
    let next: () -> Void
    @State private var shown = false

    var body: some View {
        VStack(spacing: 0) {
            Spacer()
            OrbitMark(size: 72, tile: true)
                .scaleEffect(shown ? 1 : 0.92)
                .opacity(shown ? 1 : 0)
                .padding(.bottom, 22)
            Text("Engram").textStyle(.display).padding(.bottom, 10)
            Text("Drop it now. Pick it up tomorrow, in any agent.")
                .textStyle(.bodyLarge, Palette.text2)
                .padding(.bottom, 26)
            Button("Begin", action: next)
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
            Spacer()
            Spacer()
        }
        .frame(maxWidth: .infinity)
        .onAppear {
            withAnimation(Motion.reduceMotion ? nil : Motion.settle.delay(0.1)) { shown = true }
        }
    }
}

// MARK: - 1. Vault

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
        } action: {
            Button("Continue", action: next).buttonStyle(.primary).keyboardShortcut(.defaultAction)
        }
    }

    private var displayPath: String {
        let path = client.status?.vaultDir ?? "~/Engram"
        let home = NSHomeDirectory()
        return path.hasPrefix(home) ? "~" + path.dropFirst(home.count) : path
    }

    private var detail: String {
        guard let count = client.status?.captureCount else { return "Starting Engram…" }
        return count == 0 ? "New folder · 0 files" : "\(count) saves already here"
    }
}

// MARK: - 2. First thought

private struct FirstThoughtStep: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    let next: () -> Void
    @State private var startCount: Int?
    @State private var saved: SearchHit?

    var body: some View {
        StepFrame(step: 2, title: "Save your first thought", message: "Press the shortcut anywhere and type anything. This is the whole habit.") {
            VStack(alignment: .leading, spacing: 0) {
                SettingRow(title: "Capture shortcut", detail: "Click to record another") {
                    ShortcutRecorder(app: app)
                }
                HStack(spacing: 10) {
                    if let saved {
                        Dot(color: Palette.ok, size: 7)
                        Text("Saved “\(saved.title)”").textStyle(.bodyMedium).lineLimit(1)
                    } else {
                        PulsingDot()
                        Text("Waiting for your first thought").textStyle(.bodyMedium, Palette.accent)
                        Spacer()
                        QuietLink("Open it for me") { app.openCapture() }
                    }
                }
                .padding(.top, 14)
                .hairline(.top)
            }
        } action: {
            if saved != nil {
                Button("Continue", action: next).buttonStyle(.primary).keyboardShortcut(.defaultAction)
            } else {
                HStack(spacing: 16) {
                    Text("Nothing leaves this Mac").textStyle(.secondary, Palette.text3)
                    QuietLink("Skip", action: next)
                }
            }
        }
        .onAppear { startCount = client.status?.captureCount }
        .onChange(of: client.status?.captureCount) { _, count in
            guard let count else { return }
            guard let start = startCount else { startCount = count; return }
            if count > start { Task { await loadLatest() } }
        }
    }

    private func loadLatest() async {
        let latest = try? await client.fetchCaptures(CaptureQuery(limit: 1)).first
        withAnimation(Motion.settle) { saved = latest }
    }
}

private struct PulsingDot: View {
    @State private var on = false
    var body: some View {
        ZStack {
            Circle().fill(Palette.accent.opacity(0.25)).frame(width: 14, height: 14).scaleEffect(on ? 1 : 0.4).opacity(on ? 0 : 1)
            Dot(color: Palette.accent, size: 7)
        }
        .frame(width: 14, height: 14)
        .onAppear {
            guard !Motion.reduceMotion else { return }
            withAnimation(.easeOut(duration: 1.4).repeatForever(autoreverses: false)) { on = true }
        }
    }
}

// MARK: - 3. Permissions

/// One System Settings privacy pane Engram asks for, with how to check and open it.
private struct Permission: Identifiable {
    let id: String
    let title: String
    let pane: String
    let why: String
    let check: () -> Bool

    static let all: [Permission] = [
        Permission(
            id: "accessibility", title: "Let Engram see what you're looking at", pane: "Accessibility",
            why: "So capture can pick up the page and the text you selected. Nothing is read until you press the shortcut.",
            check: { AXIsProcessTrusted() }
        ),
        Permission(
            id: "screen", title: "Let Engram read screenshots", pane: "Screen Recording",
            why: "So text in a screenshot you save can be searched. It's read on this Mac.",
            check: { CGPreflightScreenCaptureAccess() }
        ),
        Permission(
            id: "automation", title: "Let Engram read your browser's tab", pane: "Automation",
            why: "So a page saves with its real address. macOS asks once per browser, the first time you capture from it.",
            check: { false }
        ),
    ]

    var settingsURL: URL? {
        let anchor = switch id {
        case "accessibility": "Privacy_Accessibility"
        case "screen": "Privacy_ScreenCapture"
        default: "Privacy_Automation"
        }
        return URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)")
    }

    /// Automation can't be dragged in; macOS prompts on first use instead.
    var isDragged: Bool { id != "automation" }
}

private struct PermissionsStep: View {
    let next: () -> Void
    @State private var index = 0
    @State private var granted = false
    private let timer = Timer.publish(every: 1, on: .main, in: .common).autoconnect()

    private var permission: Permission { Permission.all[index] }

    var body: some View {
        StepFrame(
            step: 3,
            eyebrow: "permission \(index + 1) of \(Permission.all.count)",
            title: permission.title,
            message: permission.why
        ) {
            HStack(alignment: .center, spacing: 18) {
                if permission.isDragged {
                    VStack(alignment: .leading, spacing: 12) {
                        AppTile()
                        Text("Drag Engram into the \(permission.pane) list.").textStyle(.secondary, Palette.text3)
                    }
                    DragArrow()
                    SettingsMock(pane: permission.pane, granted: granted)
                } else {
                    SettingsMock(pane: permission.pane, granted: granted, message: "Asked the first time")
                }
            }
            .id(permission.id)
        } action: {
            HStack(spacing: 16) {
                QuietLink(granted ? "" : "Skip this one", action: advance)
                if granted {
                    Button("Continue", action: advance).buttonStyle(.primary).keyboardShortcut(.defaultAction)
                } else if permission.isDragged {
                    Button("Open System Settings", action: openSettings).buttonStyle(.primary)
                } else {
                    Button("Got it", action: advance).buttonStyle(.primary).keyboardShortcut(.defaultAction)
                }
            }
        }
        .onAppear { granted = permission.check() }
        .onReceive(timer) { _ in
            let now = permission.check()
            if now != granted { withAnimation(Motion.settle) { granted = now } }
        }
    }

    private func openSettings() {
        if DevSpace.isOn { return }
        if permission.id == "accessibility" { ContextGrabber.requestAccessibilityPermission() }
        if permission.id == "screen" { CGRequestScreenCaptureAccess() }
        if let url = permission.settingsURL { NSWorkspace.shared.open(url) }
    }

    private func advance() {
        if index + 1 < Permission.all.count {
            withAnimation(Motion.reveal) {
                index += 1
                granted = permission.check()
            }
        } else {
            next()
        }
    }
}

/// The draggable Engram tile. Dropping it into a System Settings privacy list adds the app.
private struct AppTile: View {
    var body: some View {
        HStack(spacing: 10) {
            OrbitMark(size: 26, tile: true)
            Text("Engram").textStyle(.bodyLarge)
            Spacer(minLength: 18)
            IconView(.grip, size: 14).foregroundStyle(Palette.text3)
        }
        .padding(.horizontal, 12)
        .frame(width: 190, height: 46)
        .raisedSurface(radius: 12)
        .rotationEffect(.degrees(-2))
        .onDrag { NSItemProvider(contentsOf: Bundle.main.bundleURL) ?? NSItemProvider() }
        .help("Drag into System Settings")
    }
}

private struct DragArrow: View {
    var body: some View {
        Path { p in
            p.move(to: CGPoint(x: 0, y: 6))
            p.addQuadCurve(to: CGPoint(x: 44, y: 26), control: CGPoint(x: 30, y: 2))
            p.move(to: CGPoint(x: 36, y: 26))
            p.addLine(to: CGPoint(x: 44, y: 26))
            p.addLine(to: CGPoint(x: 44, y: 18))
        }
        .stroke(Palette.text3, style: StrokeStyle(lineWidth: 1.2, lineCap: .round, dash: [3, 3]))
        .frame(width: 46, height: 30)
    }
}

/// A sketch of the System Settings list, so the drag target is recognisable.
private struct SettingsMock: View {
    let pane: String
    let granted: Bool
    var message = "Drop here"

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(pane).textStyle(.bodyMedium)
            ForEach(0..<2, id: \.self) { _ in
                HStack(spacing: 10) {
                    RoundedRectangle(cornerRadius: 4).fill(Palette.raised).frame(width: 16, height: 16)
                    Text("Another app").textStyle(.body, Palette.text2)
                }
            }
            Group {
                if granted {
                    HStack(spacing: 8) {
                        OrbitMark(size: 16, tile: true)
                        Text("Engram").textStyle(.bodyMedium)
                        Spacer()
                        IconView(.check, size: 13).foregroundStyle(Palette.ok)
                    }
                    .padding(.horizontal, 10)
                } else {
                    Text(message).textStyle(.body, Palette.text2).frame(maxWidth: .infinity)
                }
            }
            .frame(height: 36)
            .background {
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(granted ? Palette.ok.opacity(0.6) : Palette.text3, style: StrokeStyle(lineWidth: 1, dash: granted ? [] : [4, 3]))
            }
        }
        .padding(14)
        .frame(width: 220)
        .ringed(Palette.panel, radius: 12, ring: Palette.line2)
    }
}

// MARK: - 4. Agents

private struct AgentsStep: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    let next: () -> Void
    @State private var chosen: Set<String> = []
    @State private var harnesses: [HarnessStatus] = []
    @State private var sawT3Code = false
    @State private var seeded = false
    @State private var busy = false
    @State private var failed: [String] = []

    private var showT3Code: Bool {
        sawT3Code || T3CodeApp.isInstalledOnMac || harnesses.first(where: { $0.id == "t3-code" })?.installed == true
    }

    private var found: [HarnessReport] {
        let order = AgentCatalog.supported.map(\.slug)
        return (client.scan?.harnesses ?? [])
            .filter(\.detected)
            .sorted { (order.firstIndex(of: $0.slug) ?? 99) < (order.firstIndex(of: $1.slug) ?? 99) }
    }

    var body: some View {
        StepFrame(step: 4, title: "Connect your agents", message: "Turn on the ones you use. Each one gets Engram as an MCP server, so it can read and add to your brain.") {
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(found) { agent in
                        SettingRow(title: agent.displayName, detail: agent.isEngramConnected ? "Already connected" : nil) {
                            Toggle("", isOn: binding(agent))
                                .toggleStyle(QuietToggleStyle())
                                .disabled(agent.isEngramConnected)
                        }
                    }
                    if showT3Code {
                        T3CodeSetupRow(client: client, harnesses: $harnesses)
                    }
                    if found.isEmpty && !showT3Code {
                        Text(client.scan == nil ? "Looking for agents…" : "No agents found. You can connect one later in Settings.")
                            .textStyle(.body, Palette.text2)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.top, 12)
                            .hairline(.top)
                    }
                    if !failed.isEmpty {
                        Text("Couldn't connect \(failed.joined(separator: ", ")). Try again in Settings.")
                            .textStyle(.secondary, Palette.accent)
                            .padding(.top, 10)
                    }
                }
            }
            .scrollIndicators(.never)
            .frame(maxHeight: 250)
        } action: {
            HStack(spacing: 16) {
                QuietLink("Later", action: next)
                Button(busy ? "Connecting…" : "Continue", action: connect)
                    .buttonStyle(.primary)
                    .disabled(busy)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .task {
            if client.scan == nil { await client.fetchScan() }
            harnesses = (try? await client.fetchHarnessStatus(recheck: false)) ?? []
            if harnesses.first(where: { $0.id == "t3-code" })?.installed == true {
                sawT3Code = true
            }
            seed()
        }
        .onChange(of: harnesses.first(where: { $0.id == "t3-code" })?.installed) { _, installed in
            if installed == true { sawT3Code = true }
        }
        .onChange(of: client.scan) { _, _ in seed() }
    }

    private func seed() {
        guard !seeded, client.scan != nil else { return }
        seeded = true
        chosen = Set(found.filter { !$0.isEngramConnected }.map(\.slug))
    }

    private func binding(_ agent: HarnessReport) -> Binding<Bool> {
        Binding(
            get: { agent.isEngramConnected || chosen.contains(agent.slug) },
            set: { on in if on { chosen.insert(agent.slug) } else { chosen.remove(agent.slug) } }
        )
    }

    private func connect() {
        let targets = found.filter { chosen.contains($0.slug) && !$0.isEngramConnected }
        guard !targets.isEmpty, !DevSpace.isOn else { next(); return }
        busy = true
        Task {
            var failures: [String] = []
            for agent in targets {
                do { try await client.registerMcp(harness: agent.slug) } catch { failures.append(agent.displayName) }
            }
            busy = false
            failed = failures
            if failures.isEmpty { next() }
        }
    }
}

// MARK: - 5. Proof

private struct ProofStep: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    let finish: () -> Void
    @State private var latest: SearchHit?
    @State private var interviewPrompt: String?
    @State private var copiedPrompt = false
    @State private var showPromptPreview = false
    @State private var shown = false

    var body: some View {
        StepFrame(step: 5, title: "Now ask any agent", message: "Open one and ask what you just saved.") {
            VStack(alignment: .trailing, spacing: 16) {
                Text("What did I just save?")
                    .textStyle(.bodyLarge)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(Capsule().fill(Palette.raised))
                VStack(alignment: .leading, spacing: 4) {
                    if let latest {
                        Text(answerLead(latest)).textStyle(.bodyLarge, Palette.text2)
                        Text("“\(latest.title)”").textStyle(.bodyLarge)
                    } else {
                        Text("Nothing yet. Save a thought and any connected agent can find it.").textStyle(.bodyLarge, Palette.text2)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .opacity(shown ? 1 : 0)
                .offset(y: shown ? 0 : 6)

                if let prompt = interviewPrompt, !prompt.isEmpty {
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("Optional: Teach Engram about me").textStyle(.bodyMedium)
                                Text("Paste into any agent to build ~/Engram/profile.md. Never edits global harness files.")
                                    .textStyle(.secondary, Palette.text3)
                            }
                            Spacer()
                            Button(showPromptPreview ? "Hide" : "Preview") {
                                showPromptPreview.toggle()
                            }
                            .buttonStyle(.outlineSmall)
                            Button(copiedPrompt ? "Copied" : "Copy prompt") {
                                let pb = NSPasteboard.general
                                pb.clearContents()
                                pb.setString(prompt, forType: .string)
                                copiedPrompt = true
                            }
                            .buttonStyle(.outlineSmall)
                        }
                        if showPromptPreview {
                            ScrollView {
                                Text(prompt)
                                    .textStyle(.secondary, Palette.text2)
                                    .textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .frame(maxHeight: 90)
                        }
                    }
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .ringed(Palette.panel, radius: 10, ring: Palette.line2)
                }
            }
        } action: {
            Button("Open Engram") {
                app.tab = .ask
                finish()
            }
            .buttonStyle(.primary)
            .keyboardShortcut(.defaultAction)
        }
        .task {
            latest = try? await client.fetchCaptures(CaptureQuery(limit: 1)).first
            interviewPrompt = (try? await client.fetchProfile())?.interviewPrompt
            try? await Task.sleep(for: .milliseconds(Motion.reduceMotion ? 0 : 500))
            withAnimation(Motion.settle) { shown = true }
        }
    }

    private func answerLead(_ hit: SearchHit) -> String {
        let kind = LibraryKind(type: hit.type) == .notes ? "One thought" : "One save"
        guard let date = Format.date(hit.capturedAt) else { return "\(kind):" }
        let minutes = Int(Date().timeIntervalSince(date) / 60)
        let ago: String = switch minutes {
        case ..<1: "just now"
        case 1: "a minute ago"
        case 2..<60: "\(minutes) minutes ago"
        default: When.long(hit.capturedAt).lowercased()
        }
        return "\(kind), \(ago):"
    }
}
