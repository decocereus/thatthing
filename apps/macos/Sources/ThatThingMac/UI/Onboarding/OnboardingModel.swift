import Combine
import Foundation

/// State for the whole first run. Each step owns a small model so its view observes only what it
/// draws; this object ties them together and carries the projects created in step 4 to steps 5 and 6.
/// `live: false` turns off every network call and timer, for snapshots and previews.
@MainActor
final class OnboardingModel: ObservableObject {
    let client: DaemonClient
    let live: Bool
    let agents: AgentsStepModel
    let profile: ProfileStepModel
    let projects: ProjectsStepModel
    let saves: SavesStepModel
    let tryIt: TryItModel

    init(client: DaemonClient, live: Bool = true, now: @escaping () -> Date = Date.init) {
        self.client = client
        self.live = live
        agents = AgentsStepModel(client: client, live: live)
        profile = ProfileStepModel(client: client, live: live)
        projects = ProjectsStepModel(client: client, live: live)
        saves = SavesStepModel(client: client, live: live)
        tryIt = TryItModel(client: client, live: live, now: now)
        // Steps 5 and 6 read `projects.created` through this model.
        projectsChanged = projects.objectWillChange.sink { [weak self] _ in self?.objectWillChange.send() }
    }

    private var projectsChanged: AnyCancellable?

    /// Projects to try, from step 4. Without any, fall back to the spaces the library already has.
    var tryProjects: [TryProject] {
        if !projects.created.isEmpty {
            return projects.created.map { TryProject(name: $0.name, slug: $0.slug, planCaptureID: $0.planCaptureID) }
        }
        let spaces = (client.status?.spaceCounts ?? []).filter { !["inbox", ""].contains($0.slug) }
        return spaces.map { TryProject(name: $0.name, slug: $0.slug, planCaptureID: nil) }
    }
}

struct TryProject: Identifiable, Equatable {
    var id: String { slug }
    let name: String
    let slug: String
    /// The plan note, used as context for a handoff. Spaces without one can only be copied.
    let planCaptureID: String?
}

enum OnboardingText {
    static let sectionNames = ["About Me", "Focus & Projects", "Tools & Taste", "Communication", "Working Constraints"]

    static let freshQuestions = [
        "What do you spend most of your working day on?",
        "Which projects matter most right now, and what does done look like?",
        "What tools and languages do you reach for?",
        "How should an assistant talk to you? Length, tone, pushback.",
        "Anything an assistant must never do?",
    ]

    /// Same rule as the daemon's `slugify`: ASCII letters and digits, lowercased, runs of anything
    /// else collapse to one dash, at most 60 characters, no leading or trailing dash.
    static func slug(_ name: String) -> String {
        var out = ""
        var previousDash = false
        for ch in name {
            if out.count >= 60 { break }
            if ch.isASCII, ch.isLetter || ch.isNumber {
                out.append(Character(ch.lowercased()))
                previousDash = false
            } else if !previousDash, !out.isEmpty {
                out.append("-")
                previousDash = true
            }
        }
        while out.hasSuffix("-") { out.removeLast() }
        return out
    }

    static func planKey(_ slug: String) -> String { "project/\(slug)/plan" }

    static func kickoffPrompt(project: String, slug: String) -> String {
        "I'm starting work on \(project). Use That Thing to pull everything I've saved about it. "
            + "List what's useful and what's missing, then draft \(planKey(slug)) for me to approve."
    }

    /// Profile Markdown in the daemon's shape: `# About Me` with its bullets, then one `## Section`
    /// per non-empty section in order.
    static func composeProfile(_ sections: [(name: String, lines: [String])]) -> String {
        func bullets(_ lines: [String]) -> String {
            lines.map { line in
                var text = line.trimmingCharacters(in: .whitespacesAndNewlines)
                if text.hasPrefix("- ") { text.removeFirst(2) }
                return "- " + text
            }
            .joined(separator: "\n")
        }
        let cleaned = sections.map { section in
            (name: section.name, lines: section.lines.filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty })
        }
        let isAbout = { (name: String) in name.caseInsensitiveCompare("About Me") == .orderedSame }
        let about = cleaned.filter { isAbout($0.name) }.flatMap(\.lines)
        var out = "# About Me\n"
        if !about.isEmpty { out += bullets(about) + "\n" }
        for section in cleaned where !isAbout(section.name) && !section.lines.isEmpty {
            out += "\n## \(section.name)\n" + bullets(section.lines) + "\n"
        }
        return out
    }

    /// An interview answer as bullets: one per non-empty line.
    static func bullets(fromAnswer answer: String) -> [String] {
        answer.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
    }

    static func plural(_ count: Int, _ one: String, _ many: String? = nil) -> String {
        "\(count) \(count == 1 ? one : (many ?? one + "s"))"
    }
}

/// Step 6: watches the agent activity feed until a connected agent asks That Thing for saves.
@MainActor
final class TryItModel: ObservableObject {
    enum Phase: Equatable { case idle, waiting, found, failed }

    static let timeout: TimeInterval = 120
    static let pollInterval: Duration = .seconds(2)

    @Published var phase: Phase = .idle
    @Published private(set) var since: Date
    @Published private(set) var waitingSince: Date?
    /// Recall, search and profile reads since `since`, oldest first.
    @Published private(set) var calls: [AgentActivityItem] = []
    @Published var selected = 0
    @Published var agentName: String?
    @Published var openStatus: String?
    @Published var opening = false
    @Published var target: HandoffTarget?
    /// The mark's sun takes the project's color for a moment when the first call lands.
    @Published var sunTinted = false

    let client: DaemonClient
    let live: Bool
    let now: () -> Date
    private var pollTask: Task<Void, Never>?

    init(client: DaemonClient, live: Bool, now: @escaping () -> Date = Date.init) {
        self.client = client
        self.live = live
        self.now = now
        since = now()
    }

    var recallCalls: [AgentActivityItem] { calls.filter(\.isRecall) }
    var readProfile: Bool { calls.contains(where: \.isProfileRead) }

    var usedCaptures: [AgentActivityCapture] {
        var seen = Set<String>()
        return recallCalls.flatMap(\.captures).filter { seen.insert($0.id).inserted }
    }

    var callerName: String {
        if let client = recallCalls.first?.client, !client.isEmpty { return client }
        return agentName ?? "Your agent"
    }

    /// A new project choice starts over.
    func reset() {
        since = now()
        waitingSince = nil
        calls = []
        phase = .idle
    }

    /// After Open or Copy: the timeout starts now.
    func startWaiting(agent: String?) {
        if let agent { agentName = agent }
        guard phase != .found else { return }
        waitingSince = now()
        phase = .waiting
    }

    func tryAgain() {
        since = now()
        waitingSince = now()
        calls = []
        phase = .waiting
    }

    func ingest(_ items: [AgentActivityItem]) {
        let wanted = items.filter { $0.allowed && ($0.isRecall || $0.isProfileRead) }
        var merged = calls
        for item in wanted where !merged.contains(where: { Self.same($0, item) }) {
            merged.append(item)
        }
        merged.sort { $0.ts < $1.ts }
        if merged != calls { calls = merged }
        if !recallCalls.isEmpty, phase != .found { phase = .found }
    }

    func checkTimeout() {
        guard phase == .waiting, let start = waitingSince, now().timeIntervalSince(start) >= Self.timeout else { return }
        phase = .failed
    }

    func startPolling() {
        guard live else { return }
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                if let response = try? await self.client.fetchAgentActivity(since: self.since) {
                    self.ingest(response.items)
                }
                self.checkTimeout()
                try? await Task.sleep(for: Self.pollInterval)
            }
        }
    }

    func stopPolling() {
        pollTask?.cancel()
        pollTask = nil
    }

    private static func same(_ a: AgentActivityItem, _ b: AgentActivityItem) -> Bool {
        a.ts == b.ts && a.tool == b.tool && a.query == b.query && a.profile == b.profile
    }
}
