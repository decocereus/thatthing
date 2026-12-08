import SwiftUI

/// An answered question: the question bubble, the answer with numbered sources,
/// the sources as ruled rows, and the "Start a thread with this" hand-off row.
struct AnswerView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    HStack {
                        Button { model.backHome() } label: {
                            HStack(spacing: 4) { IconView(.left, size: 13); Text("Ask") }
                                .textStyle(.secondary, Palette.text2)
                        }
                        .buttonStyle(PlainPressStyle())
                        .keyboardShortcut(.escape, modifiers: [])
                        Spacer()
                        Text(model.question)
                            .textStyle(.bodyLarge)
                            .padding(.horizontal, 13)
                            .padding(.vertical, 8)
                            .background(RoundedRectangle(cornerRadius: Radius.card, style: .continuous).fill(Palette.raised))
                            .frame(maxWidth: 560, alignment: .trailing)
                    }

                    answerBody.padding(.top, 12)

                    if !model.sources.isEmpty {
                        VStack(spacing: 0) {
                            ForEach(Array(model.sources.enumerated()), id: \.element.id) { index, hit in
                                SourceRow(app: app, index: index + 1, hit: hit)
                            }
                        }
                        .padding(.top, 10)
                        .hairline(.bottom)

                        HandoffRow(app: app, model: model)
                            .padding(.top, 14)
                    }
                }
                .frame(maxWidth: 680)
                .padding(.horizontal, 22)
                .padding(.top, 18)
                .padding(.bottom, 24)
                .frame(maxWidth: .infinity)
            }
            .scrollIndicators(.never)

            AskBox(app: app, model: model, placeholder: "Ask a follow-up", compact: true)
                .frame(maxWidth: 700)
                .padding(.horizontal, 14)
                .padding(.bottom, 14)
                .padding(.top, 10)
        }
    }

    @ViewBuilder private var answerBody: some View {
        if let error = model.answerError {
            VStack(alignment: .leading, spacing: 8) {
                Text(error).textStyle(.bodyLarge, Palette.text2)
                if let login = model.loginCommand {
                    HStack(spacing: 8) {
                        Text("Sign in with").textStyle(.secondary, Palette.text3)
                        Text(login).font(.system(size: 12, design: .monospaced)).foregroundStyle(Palette.text)
                        Button("Copy") { Clipboard.copy(login) }.buttonStyle(.outlineSmall)
                    }
                }
            }
        } else if model.answer.isEmpty && model.answering {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text(model.sources.isEmpty ? "Looking through your saves" : "Reading \(model.sources.count) saves").textStyle(.bodyLarge, Palette.text3)
            }
        } else {
            AnswerText(text: model.answer)
                .textSelection(.enabled)
        }
    }
}

/// Answer prose in tx2 with bold runs in tx and `[n]` citations as small raised numbers.
struct AnswerText: View {
    let text: String

    var body: some View {
        Text(attributed)
            .font(Typeface.geist(14))
            .tracking(-0.011 * 14)
            .lineSpacing(14 * 0.6 - 4)
            .foregroundStyle(Palette.text2)
            .frame(maxWidth: .infinity, alignment: .leading)
            .fixedSize(horizontal: false, vertical: true)
    }

    private var attributed: AttributedString {
        var out = AttributedString()
        let pattern = #/\[(\d{1,2})\]/#
        var rest = Substring(text)
        while let match = rest.firstMatch(of: pattern) {
            out += markdown(String(rest[rest.startIndex..<match.range.lowerBound]))
            var cite = AttributedString("\u{2009}\(match.output.1)\u{2009}")
            cite.font = Typeface.geist(10, weight: 600)
            cite.foregroundColor = Palette.text
            cite.backgroundColor = Palette.raised
            cite.baselineOffset = 3
            out += AttributedString("\u{200A}") + cite
            rest = rest[match.range.upperBound...]
        }
        out += markdown(String(rest))
        return out
    }

    private func markdown(_ s: String) -> AttributedString {
        var a = (try? AttributedString(markdown: s, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(s)
        for run in a.runs where run.inlinePresentationIntent?.contains(.stronglyEmphasized) == true {
            a[run.range].foregroundColor = Palette.text
            a[run.range].font = Typeface.geist(14, weight: 500)
        }
        return a
    }
}

private struct SourceRow: View {
    @ObservedObject var app: AppModel
    let index: Int
    let hit: SearchHit

    var body: some View {
        Button { app.reveal(captureID: hit.id) } label: {
            HStack(spacing: 12) {
                Text("\(index)").textStyle(.secondary, Palette.text3).monospacedDigit().frame(width: 16, alignment: .leading)
                Text(hit.displayTitle).textStyle(.bodyMedium).lineLimit(1).frame(maxWidth: .infinity, alignment: .leading)
                Text(When.short(hit.capturedAt)).textStyle(.secondary, Palette.text3).monospacedDigit()
            }
            .padding(.vertical, 11)
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainPressStyle())
        .hairline(.top)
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
                Text(model.handoffStatus ?? "Sends your question and the \(countWord) saves")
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

    private var countWord: String {
        let words = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"]
        let n = min(model.sources.count, 20)
        return n < words.count ? words[n] : "\(n)"
    }
}
