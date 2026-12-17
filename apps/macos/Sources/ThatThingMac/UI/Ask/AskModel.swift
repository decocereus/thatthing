import AppKit
import Combine
import SwiftUI

struct AskTurn: Identifiable, Equatable {
    let id = UUID()
    let question: String
    let answer: String
    let sources: [SearchHit]
    let harness: String?
    let error: String?
    var interrupted: Bool = false
}

@MainActor
final class AskModel: ObservableObject {
    enum Phase: Equatable { case home, answer }

    let client: DaemonClient

    @Published var text = ""
    @Published var recent: [SearchHit] = []
    @Published var matches: [SearchHit] = []
    @Published var phase: Phase = .home

    @Published var question = ""
    @Published var answer = ""
    @Published var sources: [SearchHit] = []
    @Published var answering = false
    @Published var answerError: String?
    @Published var activeHarness: String?
    @Published var history: [AskTurn] = []
    @Published var loginCommand: String?
    @Published var handoffStatus: String?
    @Published var handingOff: HandoffTarget?

    @Published var harnesses: [HarnessStatus] = []

    @Published var selectedSources: Set<String> = []
    @Published var includeRelated = false
    @Published var usePreviousSources = true
    @Published var recallNotice: String?

    var conversation: [DaemonClient.ConversationTurn] {
        history.filter { !$0.interrupted && $0.error == nil && !$0.answer.isEmpty }
            .suffix(3).map {
                .init(question: String($0.question.prefix(1000)), answer: String($0.answer.prefix(3000)))
            }
    }

    private var searchTask: Task<Void, Never>?
    private var askTask: Task<Void, Never>?
    private var askGeneration = 0

    init(client: DaemonClient) {
        self.client = client
    }

    func loadRecent() async {
        guard let hits = try? await client.fetchCaptures(CaptureQuery(limit: 6)), !Task.isCancelled else { return }
        if hits != recent { recent = hits }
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

    func textChanged() {
        searchTask?.cancel()
        selectedSources.removeAll()
        matches = []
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

    func ask(waitingFor pendingDefaultPatch: Task<Void, Never>? = nil, selection: String? = nil, sourceID: String? = nil) {
        let q = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return }
        if let status = client.status, !status.supportsScopedRecall {
            recallNotice = "Restart That Thing to use Ask with the updated daemon."
            return
        }
        searchTask?.cancel()
        let chosen =
            phase == .answer && usePreviousSources
            ? sources.map(\.id) : matches.filter { selectedSources.contains($0.id) }.map(\.id)
        let selected = sourceID.map { [$0] } ?? (selection == nil ? chosen : [])
        let related = includeRelated
        selectedSources.removeAll()
        includeRelated = false
        usePreviousSources = true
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
        let previous = conversation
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
                for try await event in client.ask(
                    q, harness: nil, captureIDs: selected.isEmpty ? nil : selected,
                    history: previous, includeRelated: related, selection: selection)
                {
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
        selectedSources.removeAll()
        includeRelated = false
        usePreviousSources = true
        recallNotice = nil
    }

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
                app.show(space == "inbox" ? "Saved. That Thing will file it" : "Saved to \(app.spaceName(space))", dot: Palette.area(space))
                await loadRecent()
            } catch {
                text = thought
                app.show("Couldn't save: \(error.localizedDescription)")
            }
        }
    }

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
