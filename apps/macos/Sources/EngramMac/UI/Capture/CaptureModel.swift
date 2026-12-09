import AppKit
import Combine
import SwiftUI

/// Where an attachment came from. Auto-grabbed context is cleared on dismiss unless the user
/// actually authored a draft (typed a note or manually added another attachment).
enum AttachmentOrigin: Equatable {
    case autoContext
    case user
}

/// A link or image riding along with the thought. The daemon takes one of each per capture.
struct CaptureLinkCard: Equatable {
    var url: String
    var initialTitle: String? = nil
    var preview: PreviewResponse?
    var page: ExtractedPageContext?
    var loading = true
    var origin: AttachmentOrigin = .user
}

struct CaptureImageCard: Equatable {
    var png: Data
    var thumbnail: NSImage?
    var source: String
    var ocrText: String?
    var ocrDone = false
    var origin: AttachmentOrigin = .user

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.png == rhs.png && lhs.source == rhs.source && lhs.ocrText == rhs.ocrText
            && lhs.ocrDone == rhs.ocrDone && lhs.origin == rhs.origin
    }
}

/// One draft in the capture panel. It outlives the panel: Esc hides the panel and keeps it.
@MainActor
final class CaptureModel: ObservableObject {
    enum View: Equatable {
        case compose
        case ask(spaceSlug: String, captureID: String)
    }

    let client: DaemonClient

    @Published var text = "" { didSet { if text != oldValue { textChanged(old: oldValue) } } }
    @Published var link: CaptureLinkCard?
    @Published var image: CaptureImageCard?
    @Published var highlight: String? { didSet { if highlight != oldValue { refile() } } }
    @Published var view: View = .compose
    @Published var isSaving = false
    @Published var error: String?
    /// Footer label on the right: "Filing under …", "Draft kept", "Saved to …".
    @Published var fileLabel: FileLabel = .unknown
    @Published var handoffChoice: HandoffTarget?
    @Published var handoffResult: String?

    let mark = MarkAnimator()

    private var previewTask: Task<Void, Never>?
    private var extractTask: Task<Void, Never>?
    private var ocrTask: Task<String?, Never>?
    private var labelTask: Task<Void, Never>?
    private var classifyTask: Task<Void, Never>?
    /// The daemon's guess for `classifiedInput`. Kept until the next answer so the label never flickers.
    private var classified: ClassifyPreviewResponse?
    private var classifiedInput: ClassifyInput?
    private(set) var highlightOrigin: AttachmentOrigin = .user
    /// Set when the user explicitly removes an auto-attached item during a draft so reopening the
    /// same draft doesn't re-attach context they dismissed.
    private var dismissedAutoContext = false

    /// What the live guess is computed from. Requests go out only when it changes.
    private struct ClassifyInput: Equatable {
        var content: String
        var intent: String
        var title: String?
        var sourceURL: String?
        var captureType: String?
        var ocrText: String?

        var isEmpty: Bool {
            content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                && intent.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                && title == nil && sourceURL == nil
                && ocrText?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty != false
        }
    }

    /// How long typing must pause before the daemon is asked again.
    private static let classifyDebounce: Duration = .milliseconds(120)
    /// The daemon reads at most 16 KB of a preview, so there is no point sending more.
    private static let classifyMaxChars = 16_000

    init(client: DaemonClient) {
        self.client = client
    }

    enum FileLabel: Equatable {
        case unknown
        case draftKept
        /// `group` is an existing group of the area that the text names ("storytelling/hooks").
        case guess(slug: String, group: String?)
        case saved(slug: String)

        var id: String {
            switch self {
            case .unknown: "u"
            case .draftKept: "d"
            case .guess(let s, let g): "g" + s + "/" + (g ?? "")
            case .saved(let s): "s" + s
            }
        }
    }

    var hasContent: Bool {
        !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || link != nil || image != nil || highlight != nil
    }

    /// True when the user actually authored part of this draft (typed text or explicitly added an
    /// attachment), as opposed to context that was only auto-attached on panel open.
    var hasUserDraft: Bool {
        !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || link?.origin == .user
            || image?.origin == .user
            || (highlight != nil && highlightOrigin == .user)
    }

    var isEmpty: Bool { !hasContent }

    // MARK: - Context

    /// Prepares the draft when opening the capture panel. Stale auto-attached context from an
    /// untouched previous opening is cleared before applying fresh context from the active app.
    /// Returns true when a user-authored draft was preserved across openings.
    @discardableResult
    func prepareForOpen(with context: GrabbedContext?) -> Bool {
        if !hasUserDraft {
            clearDraft()
        }
        let hadDraft = hasUserDraft
        if let context {
            apply(context, origin: .autoContext)
        }
        return hadDraft
    }

    /// Adds what was grabbed from the frontmost app (`.autoContext`) or dropped by the user (`.user`).
    func apply(_ context: GrabbedContext, origin: AttachmentOrigin = .autoContext) {
        if origin == .autoContext, dismissedAutoContext {
            return
        }
        if origin == .user {
            dismissedAutoContext = false
        }
        if let png = context.clipboardImagePNG {
            if origin == .user || (image == nil && link == nil) {
                attachImage(png, source: context.sourceApp, origin: origin)
            }
            return
        }
        if let url = context.url, origin == .user || (link == nil && image == nil) {
            let target = context.targetPID.map { ($0, context.targetBundleID) }
            attachLink(url, title: context.title, origin: origin, extractionTarget: target)
        } else if origin == .user {
            let trimmed = context.text.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                text = text.isEmpty ? trimmed : text + "\n" + trimmed
            }
        }
        if let selection = PageExtractor.nonEmpty(context.selectedText), origin == .user || highlight == nil {
            highlightOrigin = origin
            highlight = selection
        }
    }

    // MARK: - Typing

    private func textChanged(old: String) {
        if text.count > old.count { mark.keystroke() }
        // A URL followed by whitespace becomes a card, as in the prototype.
        if let range = text.range(of: #"(https?://\S+)\s$"#, options: .regularExpression) {
            let url = text[range].trimmingCharacters(in: .whitespacesAndNewlines)
            text.removeSubrange(range)
            attachLink(url, title: nil)
        } else if link == nil || link?.origin == .autoContext, image == nil, text.count - old.count > 8, Self.isLoneURL(text) {
            // A pasted link on its own.
            let url = text.trimmingCharacters(in: .whitespacesAndNewlines)
            text = ""
            attachLink(url, title: nil)
        }
        refile()
    }

    private static func isLoneURL(_ s: String) -> Bool {
        let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
        guard t.count > 10, !t.contains(where: \.isWhitespace), t.hasPrefix("http://") || t.hasPrefix("https://") else { return false }
        return URL(string: t)?.host?.contains(".") == true
    }

    /// Updates "Filing under …" right away from what is known, then asks the daemon once typing
    /// pauses. A daemon answer replaces the local guess until the draft changes again.
    func refile() {
        guard view == .compose, !isSaving else { return }
        scheduleClassify()
        updateFileLabel()
    }

    private func updateFileLabel() {
        guard view == .compose, !isSaving else { return }
        if case .draftKept = fileLabel { return }
        let next: FileLabel = guessSpace().map { .guess(slug: $0, group: guessGroup()) } ?? .unknown
        if next != fileLabel { fileLabel = next }
    }

    /// Asks `POST /api/classify/preview` about the current draft, debounced. Any earlier request
    /// is cancelled. If the daemon can't be reached the local guess stays.
    private func scheduleClassify() {
        let input = classifyInput()
        guard input != classifiedInput || classified == nil else { return }
        classifyTask?.cancel()
        guard !input.isEmpty else {
            classified = nil
            classifiedInput = nil
            return
        }
        classifyTask = Task { [weak self] in
            try? await Task.sleep(for: Self.classifyDebounce)
            guard !Task.isCancelled, let self else { return }
            let answer = try? await self.client.classifyPreview(
                content: input.content, intent: input.intent, title: input.title,
                sourceURL: input.sourceURL, captureType: input.captureType, ocrText: input.ocrText
            )
            guard !Task.isCancelled, self.classifyInput() == input else { return }
            self.classified = answer
            self.classifiedInput = answer == nil ? nil : input
            self.updateFileLabel()
        }
    }

    /// The draft as the daemon will see it, without the image bytes.
    private func classifyInput() -> ClassifyInput {
        let thought = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let quote = highlight.map { "\n\n" + $0 } ?? ""
        let input: ClassifyInput
        if let image {
            // Send the exact same `content`, `title`, and `ocrText` fields as `payload()` so the
            // daemon runs identical OCR cleaning (20k char cap + heading strip) on preview and save.
            input = ClassifyInput(
                content: thought.isEmpty ? "Screenshot" : thought, intent: thought,
                title: Self.ocrTitle(from: image.ocrText),
                captureType: "screenshot", ocrText: image.ocrText)
        } else if let link {
            let page = link.page?.hasRichBody == true ? (link.page?.bodyMarkdown).map { "\n\n" + $0 } ?? "" : ""
            let inferredType =
                link.preview?.captureType
                ?? link.page?.captureTypeHint
                ?? (PageExtractor.isYouTubeWatchURL(link.url) ? CaptureKind.video.apiValue : nil)
            input = ClassifyInput(
                content: thought + quote + page, intent: thought,
                title: link.preview?.title ?? link.page?.title ?? link.initialTitle,
                sourceURL: link.url,
                captureType: inferredType)
        } else {
            input = ClassifyInput(content: thought + quote, intent: "", captureType: "note")
        }
        var capped = input
        capped.content = String(input.content.prefix(Self.classifyMaxChars))
        return capped
    }

    /// First readable line of OCR text, skipping blank lines and the `## Text in Image` heading
    /// so preview and save match the daemon's `clean_ocr_text`.
    private static func ocrTitle(from raw: String?) -> String? {
        raw?.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty && $0 != "## Text in Image" }
    }

    /// The daemon's group for the guessed area, if it found one the draft names.
    private func guessGroup() -> String? {
        guard let classified, classified.space != "inbox", classified.space == guessSpace() else { return nil }
        return classified.group
    }

    /// The daemon's live guess when it has one. Otherwise the link preview's area, then the
    /// typed words matched against area names and descriptions (works with the daemon down).
    func guessSpace() -> String? {
        if let classified {
            if classified.space != "inbox" { return classified.space }
            if let suggested = link?.preview?.suggestedSpace, suggested != "inbox" { return suggested }
            return nil
        }
        if let suggested = link?.preview?.suggestedSpace, suggested != "inbox" { return suggested }
        let words = Set(text.lowercased().split { !$0.isLetter && !$0.isNumber }.map(String.init).filter { $0.count > 2 })
        guard !words.isEmpty, let spaces = client.status?.spaceCounts else { return nil }
        var best: (slug: String, score: Int)?
        for space in spaces where space.slug != "inbox" {
            let vocab = (space.name + " " + space.description + " " + space.slug.replacingOccurrences(of: "-", with: " ")).lowercased()
            let keys = Set(vocab.split { !$0.isLetter && !$0.isNumber }.map(String.init).filter { $0.count > 2 })
            let score = words.reduce(0) { acc, w in acc + (keys.contains { $0.hasPrefix(w) || w.hasPrefix($0) } ? 1 : 0) }
            if score > 0, score > (best?.score ?? 0) { best = (space.slug, score) }
        }
        return best?.slug
    }

    func reopenedWithDraft() {
        guard hasContent, view == .compose else { return }
        fileLabel = .draftKept
        labelTask?.cancel()
        labelTask = Task {
            try? await Task.sleep(for: .milliseconds(1300))
            guard !Task.isCancelled else { return }
            if fileLabel == .draftKept {
                fileLabel = .unknown
                refile()
            }
        }
    }

    // MARK: - Attachments

    func attachLink(
        _ url: String,
        title: String?,
        origin: AttachmentOrigin = .user,
        extractionTarget: (pid: pid_t, bundleID: String?)? = nil
    ) {
        if origin == .user { dismissedAutoContext = false }
        previewTask?.cancel()
        extractTask?.cancel()
        let cleanedTitle = PageExtractor.nonEmpty(title)
        link = CaptureLinkCard(url: url, initialTitle: cleanedTitle, preview: nil, page: nil, loading: true, origin: origin)
        previewTask = Task {
            let fetched = try? await client.fetchPreview(url: url)
            guard !Task.isCancelled, link?.url == url else { return }
            withAnimation(.easeOut(duration: 0.24)) {
                link?.preview = fetched
                link?.loading = false
            }
            refile()
        }
        if let target = extractionTarget {
            extractTask = Task {
                let page = await PageExtractor.extract(pid: target.pid, bundleID: target.bundleID, url: url)
                guard !Task.isCancelled, link?.url == url, page.source != .none else { return }
                link?.page = page
                if highlight == nil, !dismissedAutoContext, let selection = page.selectedText {
                    highlightOrigin = origin
                    highlight = selection
                }
                refile()
            }
        }
        refile()
    }

    func attachImage(_ png: Data, source: String, origin: AttachmentOrigin = .user) {
        if origin == .user { dismissedAutoContext = false }
        ocrTask?.cancel()
        image = CaptureImageCard(png: png, thumbnail: NSImage(data: png), source: source, origin: origin)
        let task = Task<String?, Never> { await ScreenshotOCR.recognizeText(png: png) }
        ocrTask = task
        Task {
            let text = await task.value
            guard image?.png == png else { return }
            withAnimation(.easeOut(duration: 0.24)) {
                image?.ocrText = text
                image?.ocrDone = true
            }
            refile()
        }
        refile()
    }

    /// Transfers ownership of an in-flight OCR task to the caller so saving before OCR completes
    /// can attach the recognized text after the capture is created.
    func detachOCRTask() -> Task<String?, Never>? {
        guard image != nil, image?.ocrDone == false, let task = ocrTask else { return nil }
        ocrTask = nil
        return task
    }

    func removeLink() {
        guard let removed = link else { return }
        if removed.origin == .autoContext { dismissedAutoContext = true }
        link = nil
        previewTask?.cancel()
        previewTask = nil
        extractTask?.cancel()
        extractTask = nil
        if !hasContent {
            classified = nil
            classifiedInput = nil
        }
        refile()
    }

    func removeImage() {
        guard let removed = image else { return }
        if removed.origin == .autoContext { dismissedAutoContext = true }
        image = nil
        ocrTask?.cancel()
        ocrTask = nil
        if !hasContent {
            classified = nil
            classifiedInput = nil
        }
        refile()
    }

    func removeHighlight() {
        guard highlight != nil else { return }
        if highlightOrigin == .autoContext { dismissedAutoContext = true }
        highlight = nil
        if !hasContent {
            classified = nil
            classifiedInput = nil
        }
        refile()
    }

    func removeLastAttachment() {
        if image != nil { removeImage() } else if link != nil { removeLink() } else if highlight != nil { removeHighlight() }
    }

    func enterAskView(spaceSlug: String, captureID: String) {
        previewTask?.cancel()
        previewTask = nil
        extractTask?.cancel()
        extractTask = nil
        ocrTask?.cancel()
        ocrTask = nil
        classifyTask?.cancel()
        classifyTask = nil
        classified = nil
        classifiedInput = nil
        dismissedAutoContext = false
        fileLabel = .saved(slug: spaceSlug)
        isSaving = false
        text = ""
        link = nil
        image = nil
        highlight = nil
        highlightOrigin = .user
        view = .ask(spaceSlug: spaceSlug, captureID: captureID)
    }

    func clearDraft() {
        previewTask?.cancel()
        previewTask = nil
        extractTask?.cancel()
        extractTask = nil
        ocrTask?.cancel()
        ocrTask = nil
        labelTask?.cancel()
        labelTask = nil
        classifyTask?.cancel()
        classifyTask = nil
        classified = nil
        classifiedInput = nil
        text = ""
        link = nil
        image = nil
        highlight = nil
        highlightOrigin = .user
        dismissedAutoContext = false
        error = nil
        view = .compose
        handoffChoice = nil
        handoffResult = nil
        fileLabel = .unknown
        isSaving = false
    }

    // MARK: - Save

    /// Builds the request. The typed thought is the note; with a link or image it is also the
    /// "why you saved it". Page text read from the browser is kept so paywalled pages survive.
    func payload() -> CaptureRequestPayload {
        let thought = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if let image {
            return CaptureRequestPayload(
                content: thought.isEmpty ? "Screenshot" : thought, intent: thought,
                title: Self.ocrTitle(from: image.ocrText),
                captureType: "screenshot",
                attachmentBase64: image.png.base64EncodedString(), attachmentExt: "png",
                ocrText: image.ocrText
            )
        }
        if let link {
            let preview = link.preview
            var content = thought.isEmpty ? link.url : thought
            var skip = false
            if let quote = highlight {
                content = (thought.isEmpty ? "" : thought + "\n\n") + Self.blockquote(quote)
                skip = true
            } else if let body = link.page?.bodyMarkdown, link.page?.hasRichBody == true, preview?.captureType != "video" {
                content = (thought.isEmpty ? "" : thought + "\n\n") + body
                skip = true
            }
            let inferredType =
                preview?.captureType
                ?? link.page?.captureTypeHint
                ?? (PageExtractor.isYouTubeWatchURL(link.url) ? CaptureKind.video.apiValue : nil)
            return CaptureRequestPayload(
                content: content, intent: thought,
                title: preview?.title ?? link.page?.title ?? link.initialTitle,
                author: preview?.author ?? link.page?.author,
                sourceUrl: link.url, thumbnailUrl: preview?.thumbnailURL ?? link.page?.thumbnailURL,
                captureType: inferredType,
                skipEnrich: skip, asyncEnrich: skip ? nil : true
            )
        }
        if let quote = highlight {
            return CaptureRequestPayload(
                content: (thought.isEmpty ? "" : thought + "\n\n") + Self.blockquote(quote), intent: thought, captureType: "note",
                skipEnrich: true)
        }
        return CaptureRequestPayload(content: thought, intent: "", captureType: "note", skipEnrich: true)
    }

    private static func blockquote(_ text: String) -> String {
        text.split(separator: "\n", omittingEmptySubsequences: false).map { $0.isEmpty ? ">" : "> \($0)" }.joined(separator: "\n")
    }
}

/// Drives the mark: a dot pulses and the ring turns per keystroke; on save it swallows a dot.
/// Times are read by a TimelineView, so nothing re-renders while idle.
@MainActor
final class MarkAnimator: ObservableObject {
    @Published private(set) var rotationTarget: Double = 0
    private(set) var rotationFrom: Double = 0
    private(set) var rotationStart = Date.distantPast
    private(set) var pulseStarts = Array(repeating: Date.distantPast, count: 6)
    @Published private(set) var gulpStart = Date.distantPast
    @Published var coreTint: Color?
    @Published private(set) var lastEvent = Date.distantPast
    @Published private(set) var isAnimating = false
    private var idleTask: Task<Void, Never>?
    private var keys = 0

    func keystroke() {
        keys += 1
        guard !Motion.reduceMotion else { return }
        pulse(keys % 6, delay: 0)
        spin(12)
    }

    func gulp(tint: Color) {
        coreTint = tint
        if !Motion.reduceMotion {
            gulpStart = Date()
            for i in 0..<6 { pulse(i, delay: Double(i) * 0.032) }
            spin(60)
        }
        bumpActive()
        Task {
            try? await Task.sleep(for: .milliseconds(800))
            coreTint = nil
        }
    }

    private func pulse(_ i: Int, delay: Double) {
        pulseStarts[i] = Date().addingTimeInterval(delay)
        bumpActive()
    }

    private func spin(_ deg: Double) {
        let now = Date()
        rotationFrom = rotation(at: now)
        rotationTarget += deg
        rotationStart = now
        bumpActive()
    }

    private func bumpActive() {
        lastEvent = Date()
        if !isAnimating { isAnimating = true }
        idleTask?.cancel()
        idleTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(900))
            guard !Task.isCancelled, let self else { return }
            self.isAnimating = false
        }
    }

    /// Ring angle: ease-out-expo over 500ms toward the target.
    func rotation(at t: Date) -> Double {
        let p = min(1, max(0, t.timeIntervalSince(rotationStart) / 0.5))
        let e = p >= 1 ? 1 : 1 - pow(2, -10 * p)
        return rotationFrom + (rotationTarget - rotationFrom) * e
    }

    /// Dot scale: 1 → 1.55 → 1 over 260ms.
    func pulse(_ i: Int, at t: Date) -> CGFloat {
        let dt = t.timeIntervalSince(pulseStarts[i])
        guard dt >= 0, dt < 0.26 else { return 1 }
        return 1 + 0.55 * CGFloat(sin(.pi * dt / 0.26))
    }

    /// Whole-mark scale on save: 1 → 1.14 → 1 over 300ms.
    func markScale(at t: Date) -> CGFloat {
        let dt = t.timeIntervalSince(gulpStart)
        guard dt >= 0, dt < 0.3 else { return 1 }
        return 1 + 0.14 * CGFloat(sin(.pi * dt / 0.3))
    }
}
