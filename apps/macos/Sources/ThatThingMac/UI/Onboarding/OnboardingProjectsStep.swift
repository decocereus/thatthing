import SwiftUI

struct ProjectDraft: Identifiable, Equatable {
    let id = UUID()
    var on = true
    var name: String
    var goal: String

    var slug: String { OnboardingText.slug(name) }
}

@MainActor
final class ProjectsStepModel: ObservableObject {
    @Published var rows: [ProjectDraft] = []
    @Published var suggested = false
    @Published var newName = ""
    @Published var loaded = false
    @Published var creating = false
    @Published var error: String?
    /// Kept for steps 5 and 6.
    @Published var created: [CreatedProject] = []

    let client: DaemonClient
    let live: Bool

    init(client: DaemonClient, live: Bool) {
        self.client = client
        self.live = live
    }

    /// Projects set up before this step was reached (an earlier run, or a relaunch), so the
    /// import and Try it steps still offer them.
    func loadExisting() async {
        guard live, created.isEmpty, let existing = try? await client.fetchProjects() else { return }
        if created.isEmpty { created = existing.created }
    }

    var chosen: [ProjectDraft] { rows.filter { $0.on && !$0.slug.isEmpty } }

    var summary: (lead: String, keys: String) {
        let n = chosen.count
        guard n > 0 else { return ("Creates no spaces yet", "") }
        return (
            "Creates \(OnboardingText.plural(n, "space")) and \(OnboardingText.plural(n, "plan note")): ",
            chosen.map { OnboardingText.planKey($0.slug) }.joined(separator: ", ")
        )
    }

    func load() async {
        guard live, !loaded else { return }
        let suggestions = (try? await client.fetchProjectSuggestions().projects) ?? []
        rows = suggestions.filter { !$0.name.isEmpty }.map { ProjectDraft(name: $0.name, goal: $0.goal) }
        suggested = !rows.isEmpty
        if rows.isEmpty { rows = [ProjectDraft(name: "", goal: "")] }
        loaded = true
    }

    func add() {
        let name = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        if let blank = rows.firstIndex(where: { $0.name.trimmingCharacters(in: .whitespaces).isEmpty }) {
            rows[blank].name = name
            rows[blank].on = true
        } else {
            rows.append(ProjectDraft(name: name, goal: ""))
        }
        newName = ""
    }

    func create() async -> Bool {
        guard live else { return true }
        creating = true
        error = nil
        defer { creating = false }
        do {
            let inputs = chosen.map {
                ProjectInput(
                    name: $0.name.trimmingCharacters(in: .whitespacesAndNewlines),
                    goal: $0.goal.trimmingCharacters(in: .whitespacesAndNewlines))
            }
            created = try await client.createProjects(inputs).created
            return true
        } catch {
            self.error = "Couldn't create the projects. \(error.localizedDescription)"
            return false
        }
    }
}

struct ProjectsStep: View {
    @ObservedObject var model: ProjectsStepModel
    let next: () -> Void

    var body: some View {
        StepFrame(
            step: 4, title: "What are you working on?",
            message: "Each project gets its own space and one plan note. Your agents keep that note up to date instead of saving copies."
        ) {
            VStack(alignment: .leading, spacing: 0) {
                if model.suggested { Hint("Suggested from your profile").padding(.bottom, 8) }
                VStack(spacing: 0) {
                    ForEach($model.rows) { $row in projectRow($row) }
                }
                .hairline(.bottom)
                HStack(spacing: 8) {
                    TextField("Add another project", text: $model.newName)
                        .fieldBox()
                        .frame(maxWidth: 260)
                        .onSubmit(model.add)
                    Button("Add", action: model.add)
                        .buttonStyle(.outlineSmall)
                        .disabled(model.newName.trimmingCharacters(in: .whitespaces).isEmpty)
                }
                .padding(.top, 10)
                summaryCard.padding(.top, 16)
                if let error = model.error { InlineError(error).padding(.top, 10) }
            }
            .frame(maxWidth: 620, alignment: .leading)
        } action: {
            HStack(spacing: 16) {
                QuietLink("Skip", action: next)
                Button(model.creating ? "Creating…" : "Create \(OnboardingText.plural(model.chosen.count, "project"))") {
                    Task { if await model.create() { next() } }
                }
                .buttonStyle(.primary)
                .disabled(model.chosen.isEmpty || model.creating)
                .keyboardShortcut(.defaultAction)
            }
        }
        .task { await model.load() }
    }

    private func projectRow(_ row: Binding<ProjectDraft>) -> some View {
        let value = row.wrappedValue
        return HStack(spacing: 10) {
            Button {
                row.wrappedValue.on.toggle()
            } label: {
                CheckBox(isOn: value.on)
            }
            .buttonStyle(PlainPressStyle())
            .accessibilityLabel(Text(value.name.isEmpty ? "Include this project" : "Include \(value.name)"))
            .accessibilityValue(Text(value.on ? "On" : "Off"))
            Dot(color: Palette.areaIndex(value.slug).map { Palette.areas[$0] } ?? Palette.areas[3], size: 8)
            TextField("Project name", text: row.name)
                .fieldBox(height: 28)
                .frame(width: 170)
            TextField("What does done look like?", text: row.goal)
                .fieldBox(height: 28)
        }
        .opacity(value.on ? 1 : 0.55)
        .padding(.vertical, 9)
        .hairline(.top)
    }

    private var summaryCard: some View {
        let summary = model.summary
        let text =
            Text(summary.lead).font(Typeface.geist(12.5)).foregroundColor(Palette.text2)
            + Text(summary.keys).font(.system(size: 11.5, design: .monospaced)).foregroundColor(Palette.text)
            + Text(". Reading, Personal and Inbox stay.").font(Typeface.geist(12.5)).foregroundColor(Palette.text2)
        return
            text
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .ringed(Palette.panel, radius: Radius.card, ring: Palette.line)
    }
}
