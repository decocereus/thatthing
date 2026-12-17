import AppKit
import SwiftUI

@MainActor
final class SavesStepModel: ObservableObject {
    enum Phase: Equatable { case pick, importing, groups }

    struct Choice: Equatable {
        var space: String
        var intent: String
    }

    @Published var sources: [ImportSource] = []
    @Published var maxBatch = 0
    @Published var chosen: Set<String> = []
    @Published var folder: String?
    @Published var loaded = false
    @Published var phase: Phase = .pick
    @Published var job: ImportJob?
    @Published var choices: [String: Choice] = [:]
    @Published var saving = false
    @Published var error: String?

    let client: DaemonClient
    let live: Bool
    static let pollInterval: Duration = .milliseconds(500)

    init(client: DaemonClient, live: Bool) {
        self.client = client
        self.live = live
    }

    var result: ImportResult? { job?.result }
    var groups: [ImportGroup] { result?.groups ?? [] }

    /// Bookmarks the chosen browsers hold. Markdown folders aren't counted until read.
    var importCount: Int { sources.filter { chosen.contains($0.id) && $0.id != "markdown" }.reduce(0) { $0 + $1.count } }

    var toApply: [ImportGroupChoice] {
        groups.compactMap { group in
            guard let choice = choices[group.id] else { return nil }
            let intent = choice.intent.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !intent.isEmpty || choice.space != group.suggestedSpace else { return nil }
            return ImportGroupChoice(captureIds: group.captureIDs, intent: intent, space: choice.space)
        }
    }

    func load() async {
        guard live, !loaded else { return }
        do {
            let response = try await client.fetchImportSources()
            sources = response.sources
            maxBatch = response.maxBatch
            chosen = Set(sources.filter { $0.available && $0.count > 0 && $0.id != "markdown" }.map(\.id))
            loaded = true
        } catch {
            self.error = "Couldn't look for bookmarks. \(error.localizedDescription)"
        }
    }

    func toggle(_ source: ImportSource) {
        if chosen.contains(source.id) { chosen.remove(source.id) } else { chosen.insert(source.id) }
    }

    func show(_ job: ImportJob) {
        self.job = job
        if let result = job.result, job.state == .done {
            choices = Dictionary(uniqueKeysWithValues: result.groups.map { ($0.id, Choice(space: $0.suggestedSpace, intent: "")) })
            phase = .groups
        }
    }

    func start() async {
        guard live else { return }
        error = nil
        phase = .importing
        do {
            var current = try await client.startImport(sources: Array(chosen).sorted(), folder: chosen.contains("markdown") ? folder : nil)
            job = current
            while !current.finished {
                try await Task.sleep(for: Self.pollInterval)
                current = try await client.fetchImportJob(id: current.id)
                job = current
            }
            if current.state == .failed {
                error = "The import stopped. \(current.error ?? "")".trimmingCharacters(in: .whitespaces)
                phase = .pick
            } else {
                show(current)
            }
        } catch is CancellationError {
            phase = .pick
        } catch {
            self.error = "Couldn't import. \(error.localizedDescription)"
            phase = .pick
        }
    }

    func saveGroups() async -> Bool {
        let apply = toApply
        guard live, !apply.isEmpty else { return true }
        saving = true
        error = nil
        defer { saving = false }
        do {
            _ = try await client.applyImportGroups(apply)
            return true
        } catch {
            self.error = "Couldn't save the groups. \(error.localizedDescription)"
            return false
        }
    }
}

struct SavesStep: View {
    @ObservedObject var model: SavesStepModel
    let created: [CreatedProject]
    let next: () -> Void

    private var message: String {
        model.phase == .groups && !model.groups.isEmpty
            ? "One line on why you saved each group. That reason is what lets an agent find the right thing later."
            : "Start with a library instead of an empty folder."
    }

    var body: some View {
        StepFrame(step: 5, eyebrow: "Optional", title: "Bring in what you've already saved", message: message) {
            VStack(alignment: .leading, spacing: 12) {
                switch model.phase {
                case .pick: pick
                case .importing: importing
                case .groups: groupList
                }
                if let error = model.error { InlineError(error) }
            }
            .frame(maxWidth: 620, alignment: .leading)
        } action: {
            HStack(spacing: 16) { actions }
        }
        .task { await model.load() }
    }

    // MARK: Pick

    private var pick: some View {
        VStack(alignment: .leading, spacing: 12) {
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10), count: 3), spacing: 10) {
                ForEach(model.sources) { source in tile(source) }
            }
            if model.sources.isEmpty {
                Text(model.loaded ? "No bookmarks found on this Mac." : "Looking for bookmarks…").textStyle(.body, Palette.text2)
            }
            Hint("We group what comes in by topic and ask about each group once, not each save.")
            if model.maxBatch > 0, model.importCount > model.maxBatch {
                Hint("This first import brings in \(model.maxBatch.formatted()). The rest can come in later.")
            }
        }
    }

    @ViewBuilder
    private func tile(_ source: ImportSource) -> some View {
        let on = model.chosen.contains(source.id)
        let detail = source.id == "markdown" && on ? Format.displayPath(model.folder ?? source.detail) : source.detail
        let content = VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .center) {
                Text(source.label).textStyle(.bodyMedium).lineLimit(1)
                Spacer(minLength: 6)
                if source.available { CheckBox(isOn: on) }
            }
            Text(detail).textStyle(.secondary, Palette.text2).lineLimit(2).truncationMode(.middle)
            if source.needsAccess != nil {
                InlineLink("Open System Settings") {
                    guard !DevSpace.isOn,
                        let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
                    else { return }
                    NSWorkspace.shared.open(url)
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, minHeight: 84, alignment: .topLeading)
        .background {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(on ? Palette.accent : Palette.line2, lineWidth: on ? 1.5 : 1)
        }
        if source.available {
            Button {
                if source.id == "markdown" && !on { chooseFolder(source) } else { model.toggle(source) }
            } label: {
                content.contentShape(RoundedRectangle(cornerRadius: 12))
            }
            .buttonStyle(PlainPressStyle())
            .accessibilityValue(Text(on ? "Selected" : "Not selected"))
        } else {
            content.opacity(source.needsAccess == nil ? 0.5 : 0.8)
        }
    }

    private func chooseFolder(_ source: ImportSource) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "Choose"
        panel.message = "Choose a folder of Markdown notes, such as an Obsidian vault."
        guard panel.runModal() == .OK, let url = panel.url else { return }
        model.folder = url.path
        model.chosen.insert(source.id)
    }

    // MARK: Importing

    private var importing: some View {
        let done = model.job?.done ?? 0
        let total = model.job?.total ?? 0
        let fraction = total > 0 ? min(1, Double(done) / Double(total)) : 0
        return VStack(alignment: .leading, spacing: 4) {
            LoadingLine(
                text: total > 0
                    ? "Reading \(done.formatted()) of \(total.formatted()) saves and grouping them…"
                    : "Reading your saves and grouping them…")
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(Palette.raised)
                    Capsule().fill(Palette.accent).frame(width: geo.size.width * fraction)
                }
            }
            .frame(height: 4)
            .frame(maxWidth: 420)
            .animation(Motion.reduceMotion ? nil : .linear(duration: 0.25), value: fraction)
            .accessibilityElement()
            .accessibilityLabel(Text("Import progress"))
            .accessibilityValue(Text("\(Int(fraction * 100)) percent"))
        }
    }

    // MARK: Groups

    private var spaceOptions: [(slug: String, name: String)] {
        var options = created.map { (slug: $0.space.isEmpty ? $0.slug : $0.space, name: $0.name) }
        for (slug, name) in [("reading", "Reading"), ("inbox", "Inbox")] where !options.contains(where: { $0.slug == slug }) {
            options.append((slug, name))
        }
        for group in model.groups where !options.contains(where: { $0.slug == group.suggestedSpace }) {
            options.append((group.suggestedSpace, Format.titleCase(slug: group.suggestedSpace)))
        }
        return options
    }

    private var groupList: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let result = model.result {
                Hint(summary(result))
                ForEach(result.groups) { group in groupCard(group) }
                if !result.ungroupedIDs.isEmpty {
                    Hint("\(result.ungroupedIDs.count.formatted()) more in smaller groups. Your weekly review will ask about those.")
                }
            }
        }
    }

    private func summary(_ result: ImportResult) -> String {
        var text = "Brought in \(OnboardingText.plural(result.imported, "save"))."
        if result.skippedDuplicates > 0 { text += " \(result.skippedDuplicates.formatted()) were already here." }
        if result.capped { text += " Found \(result.found.formatted()) in all. This first import took \(result.imported.formatted())." }
        return text
    }

    private func groupCard(_ group: ImportGroup) -> some View {
        let choice = Binding(
            get: { model.choices[group.id] ?? .init(space: group.suggestedSpace, intent: "") },
            set: { model.choices[group.id] = $0 })
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                Dot(color: Palette.area(choice.wrappedValue.space), size: 8)
                Text("\(OnboardingText.plural(group.count, "save")) about \(group.label)")
                    .font(Typeface.geist(13.5, weight: 500))
                    .foregroundStyle(Palette.text)
                    .lineLimit(1)
                Spacer(minLength: 8)
                Picker("Space", selection: choice.space) {
                    ForEach(spaceOptions, id: \.slug) { option in Text(option.name).tag(option.slug) }
                }
                .pickerStyle(.menu)
                .labelsHidden()
                .controlSize(.small)
                .fixedSize()
                .accessibilityLabel(Text("Space for \(group.label)"))
            }
            .padding(.bottom, 4)
            if !group.examples.isEmpty {
                Text(group.examples.joined(separator: " · "))
                    .textStyle(.secondary, Palette.text3)
                    .lineLimit(1)
                    .padding(.bottom, 8)
            }
            TextField("Why did you save these?", text: choice.intent).fieldBox()
            if !group.suggestions.isEmpty {
                HStack(spacing: 6) {
                    ForEach(group.suggestions, id: \.self) { suggestion in
                        Button {
                            choice.wrappedValue.intent = suggestion
                        } label: {
                            Text(suggestion)
                                .font(Typeface.geist(11.5))
                                .foregroundStyle(Palette.text2)
                                .lineLimit(1)
                                .padding(.horizontal, 8)
                                .frame(height: 22)
                                .ringed(radius: Radius.chip, ring: Palette.line2)
                        }
                        .buttonStyle(PlainPressStyle())
                    }
                }
                .padding(.top, 7)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .ringed(Palette.panel, radius: 14, ring: Palette.line)
    }

    // MARK: Footer

    @ViewBuilder
    private var actions: some View {
        switch model.phase {
        case .pick:
            QuietLink("Skip for now", action: next)
            Button(
                model.importCount > 0
                    ? "Import \(min(model.importCount, model.maxBatch > 0 ? model.maxBatch : .max).formatted())" : "Import"
            ) {
                Task { await model.start() }
            }
            .buttonStyle(.primary)
            .disabled(model.chosen.isEmpty)
            .keyboardShortcut(.defaultAction)
        case .importing:
            QuietLink("Skip for now", action: next)
            Button("Save groups") {}.buttonStyle(.primary).disabled(true)
        case .groups:
            if model.groups.isEmpty {
                Button("Continue", action: next).buttonStyle(.primary).keyboardShortcut(.defaultAction)
            } else {
                QuietLink("Ask me later", action: next)
                let n = model.toApply.count
                Button(model.saving ? "Saving…" : (n > 0 ? "Save \(OnboardingText.plural(n, "group"))" : "Save groups")) {
                    Task { if await model.saveGroups() { next() } }
                }
                .buttonStyle(.primary)
                .disabled(n == 0 || model.saving)
                .keyboardShortcut(.defaultAction)
            }
        }
    }
}
