import SwiftUI

@MainActor
final class ProfileStepModel: ObservableObject {
    enum Mode: Hashable { case importing, fresh }

    @Published var mode: Mode = .importing
    @Published var sources: [ProfileSource] = []
    @Published var chosen: Set<String> = []
    @Published var loaded = false
    @Published var question = 0
    @Published var answers = Array(repeating: "", count: OnboardingText.freshQuestions.count)
    @Published var saving = false
    @Published var error: String?
    @Published var profilePath = ""

    let client: DaemonClient
    let live: Bool
    let draft: ProfileDraftModel

    init(client: DaemonClient, live: Bool) {
        self.client = client
        self.live = live
        draft = ProfileDraftModel(client: client, live: live)
    }

    var chosenIDs: [String] { sources.map(\.id).filter(chosen.contains) }

    var savedTo: String {
        if !profilePath.isEmpty { return Format.displayPath(profilePath) }
        let vault = client.status?.vaultDir ?? ""
        return vault.isEmpty ? "profile.md" : Format.displayPath(vault + "/profile.md")
    }

    /// The interview answers, one section each, in the daemon's profile shape.
    var freshMarkdown: String {
        OnboardingText.composeProfile(
            zip(OnboardingText.sectionNames, answers).map { (name: $0, lines: OnboardingText.bullets(fromAnswer: $1)) })
    }

    var hasAnswers: Bool { answers.contains { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty } }

    func load() async {
        guard live, !loaded else { return }
        do {
            // Missing files would only be noise; about-me notes stay listed so people learn the tag.
            sources = try await client.fetchProfileSources().sources.filter { $0.available || $0.id == "vault-about-me" }
            chosen = Set(sources.filter { $0.available && $0.count > 0 }.map(\.id))
            loaded = true
        } catch {
            self.error = "Couldn't look for what your assistants know. \(error.localizedDescription)"
        }
        if let profile = try? await client.fetchProfile() { profilePath = profile.path }
    }

    func toggle(_ source: ProfileSource) {
        guard source.available else { return }
        if chosen.contains(source.id) { chosen.remove(source.id) } else { chosen.insert(source.id) }
    }

    /// Writes only when the person pressed Save.
    func save(_ markdown: String) async -> Bool {
        guard live else { return true }
        saving = true
        error = nil
        defer { saving = false }
        do {
            let saved = try await client.saveProfile(content: markdown)
            profilePath = saved.path
            return true
        } catch {
            self.error = "Couldn't save your profile. \(error.localizedDescription)"
            return false
        }
    }
}

struct ProfileStep: View {
    @ObservedObject var model: ProfileStepModel
    @ObservedObject var draft: ProfileDraftModel
    let next: () -> Void

    private var message: String {
        model.mode == .fresh
            ? "Five short questions. Your answers become a profile every connected agent can read."
            : "Your assistants already know a lot about you. Pull it together once, check it, and every agent gets the same picture."
    }

    var body: some View {
        StepFrame(step: 3, title: "Tell your agents who you are", message: message) {
            VStack(alignment: .leading, spacing: 16) {
                PillSegments(
                    items: [ProfileStepModel.Mode.importing, .fresh], selection: $model.mode,
                    title: { $0 == .importing ? "My assistants already know me" : "Start fresh" })
                Group {
                    switch model.mode {
                    case .fresh: interview
                    case .importing: importing
                    }
                }
                if let error = model.error { InlineError(error) }
            }
        } action: {
            HStack(spacing: 16) { actions }
        }
        .task { await model.load() }
    }

    @ViewBuilder
    private var importing: some View {
        switch draft.phase {
        case .reading(let count):
            LoadingLine(text: "Reading \(OnboardingText.plural(count, "source")) and drafting your profile…")
        case .ready:
            ProfileDraftReview(model: draft, savedTo: model.savedTo)
        case .idle, .failed:
            VStack(alignment: .leading, spacing: 12) {
                if case .failed(let message) = draft.phase { InlineError(message) }
                VStack(spacing: 0) {
                    ForEach(model.sources) { source in sourceRow(source) }
                    if model.sources.isEmpty {
                        Text(model.loaded ? "Nothing found on this Mac. Try Start fresh." : "Looking on this Mac…")
                            .textStyle(.body, Palette.text2)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.vertical, 14)
                            .hairline(.top)
                    }
                }
                .hairline(.bottom)
                Hint("Read on this Mac. Nothing is uploaded.")
            }
            .frame(maxWidth: 560, alignment: .leading)
        }
    }

    private func sourceRow(_ source: ProfileSource) -> some View {
        Button {
            model.toggle(source)
        } label: {
            HStack(spacing: 12) {
                CheckBox(isOn: model.chosen.contains(source.id))
                VStack(alignment: .leading, spacing: 3) {
                    Text(source.label).textStyle(.bodyLarge)
                    if !source.detail.isEmpty {
                        Text(source.detail).textStyle(.secondary, Palette.text2)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.vertical, 11)
            .frame(minHeight: 50)
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainPressStyle())
        .disabled(!source.available)
        .opacity(source.available ? 1 : 0.5)
        .hairline(.top)
        .accessibilityValue(Text(model.chosen.contains(source.id) ? "Selected" : "Not selected"))
    }

    private var interview: some View {
        let index = min(model.question, OnboardingText.freshQuestions.count - 1)
        return VStack(alignment: .leading, spacing: 0) {
            Hint("Question \(index + 1) of \(OnboardingText.freshQuestions.count)").padding(.bottom, 6)
            Text(OnboardingText.freshQuestions[index])
                .font(Typeface.geist(15, weight: 500))
                .foregroundStyle(Palette.text)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.bottom, 10)
            ZStack(alignment: .topLeading) {
                TextEditor(text: $model.answers[index])
                    .font(Typeface.geist(13))
                    .foregroundStyle(Palette.text)
                    .scrollContentBackground(.hidden)
                    .padding(.horizontal, 5)
                    .padding(.vertical, 8)
                    .accessibilityLabel(Text(OnboardingText.freshQuestions[index]))
                if model.answers[index].isEmpty {
                    Text("A sentence or two is plenty")
                        .textStyle(.body, Palette.text3)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                        .allowsHitTesting(false)
                }
            }
            .frame(height: 84)
            .ringed(Palette.panel, radius: 8, ring: Palette.line2)
            Hint("Your agents can run this same interview later to update it.").padding(.top, 8)
        }
        .id(index)
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
        .frame(maxWidth: 520, alignment: .leading)
        .ringed(Palette.panel, radius: Radius.card, ring: Palette.line)
    }

    @ViewBuilder
    private var actions: some View {
        let last = OnboardingText.freshQuestions.count - 1
        switch model.mode {
        case .fresh:
            QuietLink("Skip", action: next)
            if model.question < last {
                Button("Next question") { withAnimation(Motion.shift) { model.question += 1 } }
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            } else {
                saveButton(model.freshMarkdown, enabled: model.hasAnswers)
            }
        case .importing:
            QuietLink("Skip", action: next)
            switch draft.phase {
            case .ready:
                if !draft.editingText { QuietLink("Edit as text") { draft.beginTextEdit() } }
                saveButton(draft.markdown, enabled: draft.editingText ? !draft.text.isEmpty : draft.keptLines > 0)
            case .reading:
                Button("Save profile") {}.buttonStyle(.primary).disabled(true)
            case .idle, .failed:
                Button("Read \(OnboardingText.plural(model.chosen.count, "source"))") {
                    Task { await draft.read(sources: model.chosenIDs) }
                }
                .buttonStyle(.primary)
                .disabled(model.chosen.isEmpty)
                .keyboardShortcut(.defaultAction)
            }
        }
    }

    private func saveButton(_ markdown: String, enabled: Bool) -> some View {
        Button(model.saving ? "Saving…" : "Save profile") {
            Task { if await model.save(markdown) { next() } }
        }
        .buttonStyle(.primary)
        .disabled(!enabled || model.saving)
        .keyboardShortcut(.defaultAction)
    }
}
