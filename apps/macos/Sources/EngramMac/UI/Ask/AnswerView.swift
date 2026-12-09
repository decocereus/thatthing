import SwiftUI

/// The Ask conversation: earlier exchanges from this session above the latest one, each with
/// the question bubble, who answered, the answer laid out as Markdown with clickable `[n]`
/// sources, and the sources as ruled rows. The latest turn ends with the hand-off row.
struct AnswerView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 0) {
                        Button {
                            model.backHome()
                        } label: {
                            HStack(spacing: 4) {
                                IconView(.left, size: 13)
                                Text("Ask")
                            }
                            .textStyle(.secondary, Palette.text2)
                        }
                        .buttonStyle(PlainPressStyle())
                        .keyboardShortcut(.escape, modifiers: [])

                        ForEach(model.history) { turn in
                            TurnView(app: app, turn: Turn(turn))
                                .padding(.top, 18)
                                .padding(.bottom, 28)
                                .hairline(.bottom)
                        }

                        TurnView(app: app, turn: current, loginCommand: model.loginCommand)
                            .padding(.top, 18)
                            .id(Self.latest)

                        if !model.sources.isEmpty {
                            HandoffRow(app: app, model: model)
                                .padding(.top, 16)
                        }
                    }
                    .frame(maxWidth: 680)
                    .padding(.horizontal, 22)
                    .padding(.top, 18)
                    .padding(.bottom, 24)
                    .frame(maxWidth: .infinity)
                }
                .scrollIndicators(.never)
                .onChange(of: model.history.count) {
                    withAnimation(Motion.reduceMotion ? nil : Motion.reveal) {
                        proxy.scrollTo(Self.latest, anchor: .top)
                    }
                }
            }

            AskBox(app: app, model: model, placeholder: "Ask a follow-up", compact: true)
                .frame(maxWidth: 700)
                .padding(.horizontal, 14)
                .padding(.bottom, 14)
                .padding(.top, 10)
        }
    }

    private static let latest = "latest-turn"

    private var current: Turn {
        Turn(
            question: model.question, answer: model.answer, sources: model.sources,
            harness: model.activeHarness, error: model.answerError, answering: model.answering)
    }
}

/// What one exchange shows, for the live turn and the ones above it.
private struct Turn {
    let question: String
    let answer: String
    let sources: [SearchHit]
    let harness: String?
    let error: String?
    let answering: Bool
    let interrupted: Bool

    init(
        question: String, answer: String, sources: [SearchHit], harness: String?,
        error: String?, answering: Bool, interrupted: Bool = false
    ) {
        self.question = question
        self.answer = answer
        self.sources = sources
        self.harness = harness
        self.error = error
        self.answering = answering
        self.interrupted = interrupted
    }

    init(_ past: AskTurn) {
        self.init(
            question: past.question, answer: past.answer, sources: past.sources,
            harness: past.harness, error: past.error, answering: false, interrupted: past.interrupted
        )
    }

    var agentName: String? { harness.map(HandoffTarget.named) }
}

private struct TurnView: View {
    @ObservedObject var app: AppModel
    let turn: Turn
    var loginCommand: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Spacer(minLength: 80)
                Text(turn.question)
                    .textStyle(.bodyLarge)
                    .lineSpacing(3)
                    .textSelection(.enabled)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(RoundedRectangle(cornerRadius: Radius.card, style: .continuous).fill(Palette.raised))
                    .fixedSize(horizontal: false, vertical: true)
            }

            Attribution(turn: turn)
                .padding(.top, 18)

            answerBody
                .padding(.top, 10)

            if !turn.sources.isEmpty {
                VStack(alignment: .leading, spacing: 0) {
                    SectionLabel("From your saves")
                        .padding(.bottom, 6)
                    ForEach(Array(turn.sources.enumerated()), id: \.element.id) { index, hit in
                        SourceRow(app: app, index: index + 1, hit: hit)
                    }
                }
                .padding(.top, 22)
                .hairline(.bottom)
            }
        }
        .environment(
            \.openURL,
            OpenURLAction { url in
                guard url.scheme == AnswerInline.citeScheme else { return .systemAction }
                if let n = Int(url.host ?? ""), turn.sources.indices.contains(n - 1) {
                    withAnimation(Motion.shift) { app.reveal(captureID: turn.sources[n - 1].id) }
                }
                return .handled
            })
    }

    @ViewBuilder private var answerBody: some View {
        if let error = turn.error {
            VStack(alignment: .leading, spacing: 8) {
                Text(error).textStyle(.bodyLarge, Palette.text2).fixedSize(horizontal: false, vertical: true)
                if let login = loginCommand {
                    HStack(spacing: 8) {
                        Text("Sign in with").textStyle(.secondary, Palette.text3)
                        Text(login).font(.system(size: 12, design: .monospaced)).foregroundStyle(Palette.text)
                        Button("Copy") { Clipboard.copy(login) }.buttonStyle(.outlineSmall)
                    }
                }
            }
        } else if turn.answer.isEmpty && turn.answering {
            EmptyView()
        } else {
            AnswerMarkdown(text: turn.answer)
                .equatable()
                .textSelection(.enabled)
        }
    }
}

/// "Answered by Claude Code", or a pulsing dot with what is happening while the answer streams.
private struct Attribution: View {
    let turn: Turn

    var body: some View {
        HStack(spacing: 7) {
            if turn.answering {
                PulseDot()
                Text(status).textStyle(.label, Palette.text3)
            } else if turn.interrupted {
                Dot(color: Palette.text3, size: 5)
                Text(turn.agentName.map { "Interrupted · \($0)" } ?? "Interrupted").textStyle(.label, Palette.text3)
            } else if turn.error == nil, let name = turn.agentName {
                Dot(color: Palette.accent, size: 5)
                Text("Answered by \(name)").textStyle(.label, Palette.text3)
            } else if turn.error != nil {
                Dot(color: Palette.text3, size: 5)
                Text(turn.agentName.map { "\($0) couldn't answer" } ?? "Couldn't answer").textStyle(.label, Palette.text3)
            }
        }
        .frame(height: 16)
        .animation(Motion.shift, value: turn.answering)
    }

    private var status: String {
        if turn.sources.isEmpty { return "Looking through your saves" }
        let saves = turn.sources.count == 1 ? "1 save" : "\(turn.sources.count) saves"
        guard let name = turn.agentName else { return "Reading \(saves)" }
        return turn.answer.isEmpty ? "\(name) is reading \(saves)" : "\(name) is answering"
    }
}

private struct PulseDot: View {
    @State private var lit = false

    var body: some View {
        Dot(color: Palette.accent, size: 6)
            .opacity(lit ? 1 : 0.25)
            .onAppear {
                guard !Motion.reduceMotion else {
                    lit = true
                    return
                }
                withAnimation(.easeInOut(duration: 0.8).repeatForever(autoreverses: true)) { lit = true }
            }
    }
}

private struct SourceRow: View {
    @ObservedObject var app: AppModel
    let index: Int
    let hit: SearchHit

    var body: some View {
        Button {
            withAnimation(Motion.shift) { app.reveal(captureID: hit.id) }
        } label: {
            HStack(spacing: 10) {
                Text("\(index)")
                    .font(Typeface.geist(10.5, weight: 600))
                    .foregroundStyle(Palette.text)
                    .monospacedDigit()
                    .frame(minWidth: 18, minHeight: 18)
                    .background(RoundedRectangle(cornerRadius: Radius.kbd, style: .continuous).fill(Palette.raised))
                KindIcon(kind: LibraryKind(type: hit.type), size: 14)
                Text(hit.displayTitle).textStyle(.bodyMedium).lineLimit(1).frame(maxWidth: .infinity, alignment: .leading)
                Text(When.short(hit.capturedAt)).textStyle(.secondary, Palette.text3).monospacedDigit()
                IconView(.right, size: 12).foregroundStyle(Palette.text3)
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 9)
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainPressStyle())
        .hoverRow(radius: 0)
        .hairline(.top)
        .help("Open this save")
    }
}

/// "Start a thread with this" (.hand).
private struct HandoffRow: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Start a thread with this").textStyle(.bodyMedium)
                Text(model.handoffStatus ?? "Sends your question and \(savesPhrase)")
                    .textStyle(.label, model.handoffStatus == nil ? Palette.text3 : Palette.accent)
            }
            Spacer(minLength: 12)
            ForEach(HandoffTarget.allCases) { target in
                Button {
                    model.handoff(to: target, app: app)
                } label: {
                    HStack(spacing: 6) {
                        if model.handingOff == target { ProgressView().controlSize(.mini) }
                        Text(target.name)
                    }
                }
                .buttonStyle(QuietButtonStyle(kind: target == app.handoffTarget ? .primary : .outline))
                .disabled(model.answering || model.handingOff != nil || model.status(of: target)?.supportsHandoff == false)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .ringed(Palette.panel, radius: Radius.card)
    }

    /// "the 1 save" or "the N saves", capped at the 20 the hand-off sends.
    private var savesPhrase: String {
        let n = min(model.sources.count, 20)
        return n == 1 ? "the 1 save" : "the \(n) saves"
    }
}
