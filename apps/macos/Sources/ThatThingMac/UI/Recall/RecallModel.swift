import Combine
import Foundation

@MainActor
final class RecallModel: ObservableObject {
    let context: GrabbedContext
    let agent: AskModel
    private let client: DaemonClient
    @Published var selection: String
    @Published var savedPage: SearchHit?
    @Published var related: [SearchHit] = []
    @Published var loading = false
    @Published var lookupError: String?
    @Published var searching = false
    @Published var saving = false
    @Published var saved = false
    @Published var saveError: String?
    @Published var intent = ""
    @Published var resolving = false
    private var search: Task<Void, Never>?
    private var lookup: Task<Void, Never>?

    init(client: DaemonClient, context: GrabbedContext) {
        self.client = client
        self.agent = AskModel(client: client)
        self.context = context
        selection = PageExtractor.nonEmpty(context.selectedText) ?? ""
    }

    var url: String? { context.url.flatMap(PageExtractor.normalizedWebURL) }
    var hasSelection: Bool { PageExtractor.nonEmpty(selection) != nil }
    var sourceLabel: String { url.flatMap { PageExtractor.host($0) } ?? context.sourceApp }
    var canSave: Bool { !resolving && !saving && !saved && (hasSelection || (url != nil && savedPage == nil && !loading)) }
    var canAsk: Bool { !resolving && (hasSelection || savedPage != nil) }

    func start() {
        if let url {
            loading = true
            lookup = Task {
                defer { loading = false }
                do {
                    let hit = try await client.savedSource(url: url)
                    guard !Task.isCancelled else { return }
                    savedPage = hit
                    related.removeAll { $0.id == hit?.id }
                } catch {
                    if !Task.isCancelled { lookupError = "Couldn’t check whether this page is saved." }
                }
            }
        }
        refreshMatches()
    }

    func refreshMatches() {
        search?.cancel()
        related = []
        let query = Self.query(for: selection)
        searching = !query.isEmpty
        guard searching else { return }
        search = Task {
            defer { if !Task.isCancelled { searching = false } }
            do {
                try await Task.sleep(for: .milliseconds(100))
                let hits = try await client.fetchCaptures(CaptureQuery(text: query, limit: 8))
                guard !Task.isCancelled else { return }
                related = Self.matches(hits, query: query, excluding: savedPage?.id)
            } catch {
                if !Task.isCancelled { lookupError = "Couldn’t search your saves." }
            }
        }
    }

    private static let filler = Set(
        "the an and if but from were this that have had has was with just for than are been our their now they she his her your you yours which under would could should into how any why all about out like here when there what where who will can one not only also more some through"
            .split(separator: " ").map(String.init))

    static func query(for selection: String) -> String {
        var seen = Set<String>()
        let terms = selection.lowercased().split { !$0.isLetter && !$0.isNumber }
            .map(String.init).filter { $0.count > 1 && $0.count <= 64 && !filler.contains($0) && seen.insert($0).inserted }
        return terms.prefix(24).joined(separator: " ")
    }

    static func matches(_ hits: [SearchHit], query: String, excluding id: String?) -> [SearchHit] {
        let terms = Set(query.split(separator: " "))
        return Array(
            hits.filter { hit in
                guard hit.id != id else { return false }
                let content = [hit.title, hit.intent, hit.snippet, hit.summary ?? "", hit.tags.joined(separator: " ")].joined(
                    separator: " ")
                let tokens = Set(content.lowercased().split { !$0.isLetter && !$0.isNumber })
                return terms.intersection(tokens).count >= min(terms.count, terms.count > 6 ? 3 : 2)
            }.prefix(2))
    }

    func payload() -> CaptureRequestPayload {
        let quote = PageExtractor.nonEmpty(selection)
        let note = intent.trimmingCharacters(in: .whitespacesAndNewlines)
        return CaptureRequestPayload(
            content: quote.map(CaptureModel.blockquote) ?? url ?? "", intent: note,
            title: quote.map { String($0.prefix(90)) } ?? context.title, sourceUrl: url,
            captureType: quote == nil ? nil : "note", skipEnrich: quote != nil, asyncEnrich: quote == nil)
    }

    func save() async {
        guard canSave else { return }
        saving = true
        saveError = nil
        let request = payload()
        defer { saving = false }
        do {
            _ = try await client.submitCapture(request)
            saved = true
        } catch { saveError = error.localizedDescription }
    }

    func stop() {
        lookup?.cancel()
        search?.cancel()
        agent.stopAnswer()
    }
}
