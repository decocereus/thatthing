import SwiftUI

/// A drafted profile the person checks line by line before anything is saved.
/// Used by onboarding step 3 and by Settings > Profile > Build from my notes.
@MainActor
final class ProfileDraftModel: ObservableObject {
    enum Phase: Equatable {
        case idle
        case reading(sources: Int)
        case ready
        case failed(String)
    }

    struct LineID: Hashable {
        let section: Int
        let line: Int
    }

    @Published var phase: Phase = .idle
    @Published var draft: ProfileDraftResponse?
    @Published var removed: Set<LineID> = []
    @Published var editingText = false
    @Published var text = ""

    let client: DaemonClient
    let live: Bool

    init(client: DaemonClient, live: Bool) {
        self.client = client
        self.live = live
    }

    var totalLines: Int { draft?.sections.reduce(0) { $0 + $1.lines.count } ?? 0 }
    var keptLines: Int { totalLines - removed.count }

    var keptSections: [(name: String, lines: [String])] {
        (draft?.sections ?? []).enumerated().map { s, section in
            (
                name: section.name,
                lines: section.lines.enumerated().filter { !removed.contains(LineID(section: s, line: $0.offset)) }.map(\.element.text)
            )
        }
    }

    /// What Save writes: the edited text, or the kept lines composed like the daemon does.
    var markdown: String { editingText ? text : OnboardingText.composeProfile(keptSections) }

    func toggle(_ id: LineID) {
        if removed.contains(id) { removed.remove(id) } else { removed.insert(id) }
    }

    func beginTextEdit() {
        text = OnboardingText.composeProfile(keptSections)
        editingText = true
    }

    func show(_ draft: ProfileDraftResponse) {
        self.draft = draft
        removed = []
        editingText = false
        text = ""
        phase = .ready
    }

    func read(sources: [String]) async {
        guard live else { return }
        phase = .reading(sources: sources.count)
        do {
            show(try await client.draftProfile(sources: sources))
        } catch {
            phase = .failed("Couldn't draft your profile. \(error.localizedDescription)")
        }
    }

    func cancel() {
        phase = .idle
        draft = nil
        removed = []
        editingText = false
    }
}

struct ProfileDraftReview: View {
    @ObservedObject var model: ProfileDraftModel
    /// Where Save puts the profile, shown in the hint.
    let savedTo: String

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if model.editingText {
                TextEditor(text: $model.text)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(Palette.text)
                    .scrollContentBackground(.hidden)
                    .padding(10)
                    .frame(height: 250)
                    .ringed(Palette.panel, radius: 12, ring: Palette.line2)
                    .accessibilityLabel(Text("Profile text"))
            } else {
                lines
            }
            Hint(hint)
            if let reason = model.draft?.fallbackReason {
                Hint(reason)
            }
        }
        .frame(maxWidth: 600, alignment: .leading)
    }

    private var hint: String {
        let by = model.draft?.draftedByName.isEmpty == false ? model.draft?.draftedByName ?? "" : "That Thing"
        let kept = model.editingText ? "" : " \(model.keptLines) of \(model.totalLines) lines kept."
        return "Drafted by \(by).\(kept) Saved to \(savedTo), where every connected agent can read it."
    }

    private var lines: some View {
        VStack(alignment: .leading, spacing: 0) {
            let sections = Array((model.draft?.sections ?? []).enumerated())
            ForEach(sections, id: \.offset) { s, section in
                if !section.lines.isEmpty {
                    Text(section.name)
                        .textStyle(.label, Palette.text3)
                        .padding(.top, s == 0 ? 0 : 12)
                        .padding(.bottom, 4)
                    ForEach(Array(section.lines.enumerated()), id: \.offset) { l, line in
                        lineRow(line, id: ProfileDraftModel.LineID(section: s, line: l))
                    }
                }
            }
            if model.totalLines == 0 {
                Text("Nothing to add from these sources yet.").textStyle(.body, Palette.text2)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .ringed(Palette.panel, radius: Radius.card, ring: Palette.line)
    }

    private func lineRow(_ line: ProfileDraftLine, id: ProfileDraftModel.LineID) -> some View {
        let off = model.removed.contains(id)
        return HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(line.text)
                .textStyle(.body, off ? Palette.text3 : Palette.text)
                .strikethrough(off, color: Palette.text3)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            if !line.source.isEmpty { Chip(text: line.source) }
            Button {
                model.toggle(id)
            } label: {
                Group {
                    if off {
                        Image(systemName: "arrow.uturn.backward").font(.system(size: 10, weight: .semibold))
                    } else {
                        IconView(.close, size: 12)
                    }
                }
                .foregroundStyle(Palette.text3)
                .frame(width: 18, height: 18)
                .hoverRow(radius: 5)
            }
            .buttonStyle(PlainPressStyle())
            .accessibilityLabel(Text(off ? "Keep this line" : "Remove this line"))
            .help(off ? "Keep" : "Remove")
            .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 4 }
        }
        .padding(.vertical, 4)
    }
}
