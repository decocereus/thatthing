import AppKit
import SwiftUI

extension TryItModel {
    /// Claude Code first, then Codex, then T3 Code; nil when none can take a handoff.
    func loadTarget() async {
        guard live, target == nil else { return }
        let statuses = (try? await client.fetchHarnessStatus(recheck: false)) ?? []
        target = [HandoffTarget.claudeCode, .codex, .t3Code].first { candidate in
            statuses.contains { $0.id == candidate.rawValue && $0.installed && $0.supportsHandoff }
        }
    }

    /// Same handoff path as Ask and Quick Capture: a T3 Code thread, or a launch command run in Terminal.
    func open(_ project: TryProject) async {
        guard live, let target, let planID = project.planCaptureID, !opening else { return }
        if DevSpace.isOn && target == .t3Code { return }
        opening = true
        defer { opening = false }
        do {
            let prompt = OnboardingText.kickoffPrompt(project: project.name, slug: project.slug)
            let result = try await client.handoff(captureIDs: [planID], instruction: prompt, harness: target.rawValue)
            if result.launched {
                openStatus = "Thread started in \(target.name)"
                if let raw = result.threadURL, let url = URL(string: raw) { NSWorkspace.shared.open(url) }
            } else if let command = result.launchCommand {
                Clipboard.copy(command)
                openStatus =
                    TerminalLauncher.launch(command: command)
                    ? "Opened in Terminal (command also copied)"
                    : "Copied the command to start it in \(target.name)"
            }
            startWaiting(agent: target.name)
        } catch {
            openStatus = "Couldn't open \(target.name). \(error.localizedDescription)"
        }
    }
}

struct TryStep: View {
    static let shownHits = 4
    @ObservedObject var model: TryItModel
    @ObservedObject var client: DaemonClient
    let projects: [TryProject]
    @ObservedObject var rules: AgentsStepModel
    let next: () -> Void

    private var project: TryProject? { projects.indices.contains(model.selected) ? projects[model.selected] : projects.first }
    private var prompt: String {
        guard let project else { return OnboardingText.kickoffPrompt(project: "my project", slug: "my-project") }
        return OnboardingText.kickoffPrompt(project: project.name, slug: project.slug)
    }

    var body: some View {
        StepFrame(step: 6, title: "Try it on real work", message: "Give an agent a real task. You'll see which of your saves it used.") {
            ScrollViewReader { proxy in
                VStack(alignment: .leading, spacing: 0) {
                    if projects.count > 1 {
                        FlowLayout(spacing: 6) {
                            ForEach(Array(projects.enumerated()), id: \.element.id) { i, item in projectChip(item, index: i) }
                        }
                        .padding(.bottom, 12)
                    }
                    promptCard
                    if let status = model.openStatus { Hint(status).padding(.top, 8) }
                    live.padding(.top, 14)
                }
                .frame(maxWidth: 620, alignment: .leading)
                .onChange(of: model.phase) { _, phase in
                    guard phase == .found || phase == .failed else { return }
                    withAnimation(Motion.reduceMotion ? nil : Motion.reveal) { proxy.scrollTo("live-end", anchor: .bottom) }
                }
            }
        } action: {
            HStack(spacing: 16) {
                if model.phase != .found { QuietLink("Skip", action: next) }
                Button("Finish", action: next)
                    .buttonStyle(.primary)
                    .disabled(model.phase != .found)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .task {
            if model.phase == .idle { model.reset() }
            model.startPolling()
            await model.loadTarget()
        }
        .onDisappear { model.stopPolling() }
        .onChange(of: model.phase) { _, phase in
            guard phase == .found, !Motion.reduceMotion else { return }
            model.sunTinted = true
            Task {
                try? await Task.sleep(for: .milliseconds(1600))
                model.sunTinted = false
            }
        }
    }

    private func projectChip(_ item: TryProject, index: Int) -> some View {
        let on = index == model.selected
        return Button {
            guard !on else { return }
            model.selected = index
            model.reset()
        } label: {
            HStack(spacing: 6) {
                Dot(color: areaColor(item.slug), size: 8)
                Text(item.name).font(Typeface.geist(12)).foregroundStyle(on ? Palette.text : Palette.text2).lineLimit(1)
            }
            .padding(.horizontal, 10)
            .frame(height: 26)
            .background {
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(on ? Palette.accent : Palette.line2, lineWidth: on ? 1.5 : 1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainPressStyle())
        .accessibilityValue(Text(on ? "Selected" : ""))
    }

    private var promptCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(prompt)
                .font(Typeface.geist(13.5))
                .foregroundStyle(Palette.text)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                if let target = model.target, let project, project.planCaptureID != nil {
                    Button(model.opening ? "Opening…" : "Open in \(target.name)") {
                        Task { await model.open(project) }
                    }
                    .buttonStyle(.primarySmall)
                    .disabled(model.opening)
                }
                Button("Copy") {
                    Clipboard.copy(prompt)
                    model.openStatus = "Copied. Paste it into any connected agent."
                    model.startWaiting(agent: nil)
                }
                .buttonStyle(.outlineSmall)
                Spacer(minLength: 8)
                Hint("or paste into any connected agent")
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .ringed(Palette.panel, radius: 12, ring: Palette.line2)
    }

    @ViewBuilder
    private var live: some View {
        switch model.phase {
        case .idle:
            LoadingLine(text: "When an agent asks That Thing, you'll see what it found here.", still: true)
        case .waiting:
            LoadingLine(text: "Waiting for an agent to ask That Thing…")
        case .found:
            found
        case .failed:
            failed
        }
    }

    private var found: some View {
        let captures = model.usedCaptures
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                ThatThingMark(size: 18, coreColor: model.sunTinted ? areaColor(project?.slug ?? "") : Palette.sun)
                Text(
                    captures.isEmpty
                        ? "\(model.callerName) asked That Thing. Nothing matched yet."
                        : "\(model.callerName) used \(captures.count) of your saves"
                )
                .textStyle(.bodyMedium)
            }
            .padding(.bottom, 4)
            ForEach(captures.prefix(Self.shownHits)) { capture in
                hitRow(
                    title: capture.title.isEmpty ? "Untitled" : capture.title,
                    detail: capture.intent.isEmpty ? "No reason saved yet" : "You saved it for: \(capture.intent)",
                    space: capture.space)
            }
            if captures.count > Self.shownHits {
                Text("and \(captures.count - Self.shownHits) more")
                    .textStyle(.secondary, Palette.text3)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .hairline(.top)
            }
            if model.readProfile {
                hitRow(title: "Read your profile", detail: "Your background, projects and preferences", space: nil)
            }
            HStack(spacing: 12) {
                Text("It will draft \(OnboardingText.planKey(project?.slug ?? "my-project")). Nothing is saved until you approve it.")
                    .font(Typeface.geist(12.5))
                    .foregroundStyle(Palette.text)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
            .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Palette.raised))
            .padding(.top, 10)
            .id("live-end")
        }
    }

    private func hitRow(title: String, detail: String, space: String?) -> some View {
        HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).textStyle(.bodyMedium).lineLimit(1)
                Text(detail).textStyle(.secondary, Palette.text2).lineLimit(2)
            }
            Spacer(minLength: 8)
            if let space, !space.isEmpty {
                HStack(spacing: 5) {
                    Dot(color: areaColor(space), size: 7)
                    Text(spaceName(space)).font(Typeface.geist(11)).foregroundStyle(Palette.text3).lineLimit(1)
                }
                .fixedSize()
            }
        }
        .padding(.vertical, 7)
        .hairline(.top)
    }

    private var failed: some View {
        let agent = model.agentName ?? "Your agent"
        return VStack(alignment: .leading, spacing: 6) {
            Text("\(agent) hasn't asked That Thing yet.").textStyle(.bodyMedium)
            VStack(alignment: .leading, spacing: 3) {
                Text("1. It was already open, so it hasn't loaded the new rules. Quit and reopen it.")
                Text("2. Then run the same prompt again.")
            }
            .font(Typeface.geist(12.5))
            .foregroundStyle(Palette.text2)
            .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                Button("Try again") { model.tryAgain() }.buttonStyle(.outlineSmall)
                Button("Copy the rules") { copyRules() }.buttonStyle(.outlineSmall)
            }
            .padding(.top, 4)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .ringed(radius: 12, ring: Palette.line2)
        .id("live-end")
    }

    private func copyRules() {
        if let text = rules.rules?.text, !text.isEmpty {
            Clipboard.copy(text)
            model.openStatus = "Copied the rules."
            return
        }
        Task {
            guard let fetched = try? await client.fetchRulesStatus() else { return }
            rules.rules = fetched
            Clipboard.copy(fetched.text)
            model.openStatus = "Copied the rules."
        }
    }

    private func areaColor(_ slug: String) -> Color {
        Palette.areaIndex(slug).map { Palette.areas[$0] } ?? Palette.text3
    }

    private func spaceName(_ slug: String) -> String {
        projects.first { $0.slug == slug }?.name ?? client.status?.spaceName(for: slug) ?? Format.titleCase(slug: slug)
    }
}

/// Lays chips out in rows, wrapping when a row is full.
struct FlowLayout: Layout {
    var spacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0
        var y: CGFloat = 0
        var rowHeight: CGFloat = 0
        var widest: CGFloat = 0
        for view in subviews {
            let size = view.sizeThatFits(.unspecified)
            if x > 0, x + size.width > width {
                y += rowHeight + spacing
                x = 0
                rowHeight = 0
            }
            x += size.width + spacing
            widest = max(widest, x - spacing)
            rowHeight = max(rowHeight, size.height)
        }
        return CGSize(width: widest, height: y + rowHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX
        var y = bounds.minY
        var rowHeight: CGFloat = 0
        for view in subviews {
            let size = view.sizeThatFits(.unspecified)
            if x > bounds.minX, x + size.width > bounds.maxX {
                y += rowHeight + spacing
                x = bounds.minX
                rowHeight = 0
            }
            view.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            x += size.width + spacing
            rowHeight = max(rowHeight, size.height)
        }
    }
}
