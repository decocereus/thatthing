import AppKit
import Combine
import SwiftUI

/// A recent save with what agents did with it.
struct RecentSave: Identifiable, Equatable {
    let hit: SearchHit
    /// The latest hand-off recorded on the capture, if any.
    var handoff: CaptureHandoff?
    var id: String { hit.id }
}

/// A finished question and answer kept above the latest one while the user asks follow-ups.
struct AskTurn: Identifiable, Equatable {
    let id = UUID()
    let question: String
    let answer: String
    let sources: [SearchHit]
    let harness: String?
    let error: String?
    var interrupted: Bool = false
}

/// State behind the Ask tab. Lives on AppModel so it survives tab switches.
@MainActor
final class AskModel: ObservableObject {
    enum Phase: Equatable { case home, answer }

    let client: DaemonClient

    @Published var text = ""
    @Published var recent: [RecentSave] = []
    @Published var matches: [SearchHit] = []
    @Published var phase: Phase = .home

    // Answer
    @Published var question = ""
    @Published var answer = ""
    @Published var sources: [SearchHit] = []
    @Published var answering = false
    @Published var answerError: String?
    /// The bridge that answered the latest question (`claude`, `codex`, ...), from the `sources` event.
    @Published var activeHarness: String?
    /// Earlier exchanges in this Ask session, oldest first. Cleared on `backHome()`.
    @Published var history: [AskTurn] = []
    @Published var loginCommand: String?
    @Published var handoffStatus: String?
    @Published var handingOff: HandoffTarget?

    @Published var harnesses: [HarnessStatus] = []

    private var searchTask: Task<Void, Never>?
    private var askTask: Task<Void, Never>?
    /// Monotonic token so a cancelled Ask task can never clear `answering` on a newer request.
    private var askGeneration = 0

    init(client: DaemonClient) {
        self.client = client
    }

    var totalSaves: Int { client.status?.captureCount ?? 0 }

    // MARK: - Loading

    func loadRecent() async {
        guard let hits = try? await client.fetchCaptures(CaptureQuery(limit: 3)) else { return }
        let saves = hits.map { RecentSave(hit: $0, handoff: $0.lastHandoff) }
        if saves != recent { recent = saves }
    }

    func loadHarnesses() async {
        if let list = try? await client.fetchHarnessStatus() { harnesses = list }
    }

    func status(of harnessID: String) -> HarnessStatus? {
        harnesses.first { $0.id == harnessID }
    }

    func status(of target: HandoffTarget) -> HarnessStatus? {
        status(of: target.rawValue)
    }

    // MARK: - Typing

    func textChanged() {
        searchTask?.cancel()
        let q = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard q.count >= 2 else {
            matches = []
            return
        }
        searchTask = Task {
            try? await Task.sleep(for: .milliseconds(140))
            guard !Task.isCancelled else { return }
            let hits = (try? await client.fetchCaptures(CaptureQuery(text: q, limit: 6))) ?? []
            guard !Task.isCancelled else { return }
            matches = hits
        }
    }

    // MARK: - Ask

    /// Sends `harness: nil` so the daemon always resolves the live persisted `default_harness`
    /// (including external edits and fallback when a configured default is missing). Awaits any
    /// in-flight menu update first so an immediate Enter after switching picks the new default.
    func ask(waitingFor pendingDefaultPatch: Task<Void, Never>? = nil) {
        let q = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return }
        let wasAnswering = answering
        askGeneration += 1
        let generation = askGeneration
        askTask?.cancel()
        if phase == .answer, !question.isEmpty, !answer.isEmpty || answerError != nil {
            history.append(
                AskTurn(
                    question: question, answer: answer, sources: sources,
                    harness: activeHarness, error: answerError, interrupted: wasAnswering && answerError == nil
                ))
        } else if phase == .home {
            history = []
        }
        question = q
        text = ""
        matches = []
        answer = ""
        sources = []
        activeHarness = nil
        answerError = nil
        loginCommand = nil
        handoffStatus = nil
        answering = true
        phase = .answer
        askTask = Task {
            await pendingDefaultPatch?.value
            guard !Task.isCancelled, askGeneration == generation else { return }
            do {
                var pending = ""
                var lastFlush = ContinuousClock.now
                let flush = {
                    guard !pending.isEmpty else { return }
                    self.answer += pending
                    pending = ""
                    lastFlush = .now
                }
                for try await event in client.ask(q, harness: nil) {
                    guard askGeneration == generation else { return }
                    switch event {
                    case .sources(let hits, let harness):
                        sources = hits
                        activeHarness = harness.isEmpty ? nil : harness
                    case .delta(let chunk):
                        pending += chunk
                        if self.answer.isEmpty || ContinuousClock.now - lastFlush >= .milliseconds(33) {
                            flush()
                        }
                    case .done(let full):
                        flush()
                        if !full.isEmpty { answer = full }
                        answering = false
                        return
                    case .failed(let message, _, let login):
                        flush()
                        answerError = message
                        loginCommand = login
                        answering = false
                        return
                    }
                }
                flush()
            } catch is CancellationError {
                return
            } catch {
                guard askGeneration == generation else { return }
                answerError = error.localizedDescription
            }
            guard askGeneration == generation else { return }
            answering = false
        }
    }

    func stopAnswer() {
        askGeneration += 1
        askTask?.cancel()
        answering = false
    }

    func backHome() {
        stopAnswer()
        phase = .home
        history = []
    }

    // MARK: - Save a thought

    func saveThought(app: AppModel) {
        let thought = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !thought.isEmpty else { return }
        text = ""
        matches = []
        Task {
            do {
                let saved = try await client.submitCapture(
                    CaptureRequestPayload(
                        content: thought, intent: "", captureType: "note", skipEnrich: true
                    ))
                let space = saved.frontmatter.space
                app.show(space == "inbox" ? "Saved. Engram will file it" : "Saved to \(app.spaceName(space))", dot: Palette.area(space))
                await loadRecent()
            } catch {
                text = thought
                app.show("Couldn't save: \(error.localizedDescription)")
            }
        }
    }

    // MARK: - Hand off

    func handoff(to target: HandoffTarget, app: AppModel) {
        let ids = Array(sources.prefix(20).map(\.id))
        guard !ids.isEmpty, handingOff == nil else { return }
        handingOff = target
        handoffStatus = nil
        Task {
            defer { handingOff = nil }
            do {
                let result = try await client.handoff(captureIDs: ids, instruction: question, harness: target.rawValue)
                if result.launched {
                    handoffStatus = "Thread started in \(target.name)"
                    app.show("Handed to \(target.name)", dot: Palette.accent)
                    if let raw = result.threadURL, let url = URL(string: raw) { NSWorkspace.shared.open(url) }
                } else if let command = result.launchCommand {
                    Clipboard.copy(command)
                    if TerminalLauncher.launch(command: command) {
                        handoffStatus = "Opened in Terminal (command also copied)"
                        app.show("Opened \(target.name) in Terminal", dot: Palette.accent)
                    } else {
                        handoffStatus = "Copied the command to start it in \(target.name)"
                        app.show("Command copied. Paste it in a terminal", dot: Palette.accent)
                    }
                }
            } catch {
                handoffStatus = error.localizedDescription
            }
        }
    }
}
