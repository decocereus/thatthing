import AppKit
import Combine
import SwiftUI

enum HUDMode: String, CaseIterable, Identifiable {
    case capture, recall

    var id: String { rawValue }

    var title: String {
        switch self {
        case .capture: "Capture"
        case .recall: "Recall"
        }
    }

    var symbol: String {
        switch self {
        case .capture: "plus.circle.fill"
        case .recall: "magnifyingglass"
        }
    }

    var shortcut: String {
        switch self {
        case .capture: "⌥⌘E"
        case .recall: "⌥⌘K"
        }
    }

    var other: HUDMode { self == .capture ? .recall : .capture }
}

enum HUDMetrics {
    static let captureWidth: CGFloat = 660
    static let recallSize = CGSize(width: 740, height: 460)
    static let headerHeight: CGFloat = 50
    /// Used until the capture view reports its measured height.
    static let captureFallbackHeight: CGFloat = 236
}

/// What a capture saves when text is highlighted: the quote, or the whole page.
enum CaptureContentScope: String, CaseIterable {
    case highlight, fullPage
}

struct HUDToast: Equatable {
    let message: String
    var isError: Bool = false
}

/// State for one presentation of the floating HUD. A new model is created each time it opens.
@MainActor
final class HUDModel: ObservableObject {
    let client: DaemonClient

    @Published var mode: HUDMode
    @Published var toast: HUDToast?
    /// Height of the capture body as SwiftUI measured it; the panel resizes to fit.
    @Published var captureBodyHeight: CGFloat = HUDMetrics.captureFallbackHeight - HUDMetrics.headerHeight

    // Capture
    @Published var sourceApp: String
    @Published var fromClipboard: Bool
    @Published var pageTitle: String?
    @Published var sourceURL: String?
    @Published var imagePNG: Data? {
        didSet {
            decodeImage()
            if mode == .capture {
                startOCR()
            } else {
                resetOCR()
            }
        }
    }
    /// Decoded once per image, so typing doesn't re-decode a multi-megabyte PNG.
    private(set) var imagePreview: NSImage?
    private(set) var imageInfo: String = ""
    @Published var intent: String = ""
    @Published var note: String
    @Published var preview: PreviewResponse?
    @Published var isLoadingPreview: Bool = false
    /// nil means the daemon picks the space.
    @Published var selectedSpace: String?
    @Published var isSaving: Bool = false
    @Published var errorMessage: String?
    /// Text highlighted in the source app. Filled from the grab, or later from the page script.
    @Published var selectedText: String?
    @Published var contentScope: CaptureContentScope
    /// The page body read from the live browser or app, once extraction finishes.
    @Published var extractedPage: ExtractedPageContext?
    @Published var isExtractingPage: Bool = false
    /// Adds `t=<secs>` to a YouTube link when a playback position is known.
    @Published var includeTimestamp: Bool = true

    // Recall
    @Published var query: String = ""
    @Published var results: [SearchHit] = []
    @Published var selectedID: String?
    @Published var isSearching: Bool = false
    @Published var hasLoadedResults: Bool = false

    var onDismiss: () -> Void = {}
    var onOpenInApp: (String) -> Void = { _ in }
    var onRequestScreenshot: () -> Void = {}

    private var previewTask: Task<Void, Never>?
    private var searchTask: Task<Void, Never>?
    private var extractionTask: Task<Void, Never>?
    /// Vision OCR of `imagePNG`. Started whenever the image changes.
    private var ocrTask: Task<String?, Never>?
    /// The text `ocrTask` found, once it finished. Nil while it runs or when the image has no text.
    private var ocrText: String?
    private var isOCRFinished = false
    /// Bumped per image, so a handed-off recognition of an earlier image can't overwrite the state.
    private var ocrGeneration = 0
    /// Set when the HUD closes so an in-flight failed save cancels its pending OCR instead of leaking it.
    private var isDismissed = false
    private let extractionTarget: (pid: pid_t, bundleID: String?)?
    private var hasStartedExtraction = false
    /// The user removed the highlight, so one the page script reports later stays out.
    private var hasDismissedHighlight = false
    /// Icon of the app the capture came from. Nil for clipboard and drops.
    private(set) lazy var sourceAppIcon: NSImage? = extractionTarget.flatMap {
        NSRunningApplication(processIdentifier: $0.pid)?.icon
    }

    init(client: DaemonClient, context: GrabbedContext, mode: HUDMode) {
        self.client = client
        self.mode = mode
        sourceApp = context.sourceApp
        fromClipboard = context.fromClipboard
        pageTitle = context.title
        sourceURL = context.url
        imagePNG = context.clipboardImagePNG
        note = Self.noteText(from: context)
        let highlight = PageExtractor.nonEmpty(context.selectedText)
        selectedText = highlight
        contentScope = highlight == nil ? .fullPage : .highlight
        extractionTarget = context.targetPID.map { ($0, context.targetBundleID) }
        decodeImage()
        if mode == .recall {
            loadResults(debounced: false)
        }
        refreshPreview()
        if mode == .capture {
            startOCR()
            startPageExtraction()
        }
    }

    /// The grabbed text minus the URL and the highlight, so the note field holds only
    /// what the preview card and highlight don't show.
    private static func noteText(from context: GrabbedContext) -> String {
        var text = context.text
        if let url = context.url {
            for suffix in ["\n\nSource: \(url)", url] where text.hasSuffix(suffix) {
                text = String(text.dropLast(suffix.count))
            }
        }
        text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if let selection = PageExtractor.nonEmpty(context.selectedText), text == selection {
            return ""
        }
        return text
    }

    var targetSize: CGSize {
        switch mode {
        case .capture:
            CGSize(width: HUDMetrics.captureWidth, height: HUDMetrics.headerHeight + captureBodyHeight)
        case .recall:
            HUDMetrics.recallSize
        }
    }

    // MARK: - Mode

    func setMode(_ newMode: HUDMode) {
        guard mode != newMode, !isSaving else { return }
        mode = newMode
        if newMode == .recall, !hasLoadedResults {
            loadResults(debounced: false)
        }
        if newMode == .capture {
            if imagePNG != nil, ocrTask == nil, !isOCRFinished {
                startOCR()
            }
            startPageExtraction()
        }
    }

    func toggleMode() {
        setMode(mode.other)
    }

    /// Return key: save in Capture, open the selection in Recall.
    func primaryAction() {
        switch mode {
        case .capture: save()
        case .recall: openSelected()
        }
    }

    // MARK: - Capture

    var hasPreviewCard: Bool {
        imagePNG != nil || sourceURL != nil
    }

    var sourceHost: String? {
        preview?.domain ?? Format.host(sourceURL)
    }

    /// `Arc • youtube.com`, `Clipboard Image`, or just the app name.
    var sourceBadge: String {
        if imagePNG != nil { return sourceApp }
        if let host = sourceHost { return "\(sourceApp) • \(host)" }
        return sourceApp
    }

    var sourceBadgeSymbol: String {
        if imagePNG != nil { return "photo" }
        if fromClipboard { return "doc.on.clipboard" }
        return sourceURL == nil ? "macwindow" : "globe"
    }

    var previewKind: CaptureKind {
        if imagePNG != nil { return .screenshot }
        if let type = preview?.captureType ?? extractedPage?.captureTypeHint ?? PageExtractor.urlCaptureTypeHint(sourceURL) {
            return CaptureKind(raw: type)
        }
        return .link
    }

    var hasHighlight: Bool {
        PageExtractor.nonEmpty(selectedText) != nil
    }

    var extractedWordCount: Int {
        extractedPage?.wordCount ?? 0
    }

    var isYouTubeSource: Bool {
        PageExtractor.isYouTubeWatchURL(sourceURL)
    }

    /// Seconds into the YouTube video, when it is past the first 5.
    var playbackTimestampSecs: Int? {
        guard isYouTubeSource, let secs = extractedPage?.currentTimestampSecs, secs > 5 else { return nil }
        return secs
    }

    /// The source URL as saved: with `t=<secs>` on YouTube when `includeTimestamp` is on.
    var effectiveSourceURL: String? {
        guard let url = sourceURL else { return nil }
        if includeTimestamp, let secs = playbackTimestampSecs {
            return PageExtractor.youTubeURL(url, atSeconds: secs)
        }
        return url
    }

    /// The extracted body is worth saving instead of letting the daemon fetch the page.
    /// A clipboard capture never uses it, since the page isn't what was grabbed.
    var hasRichExtraction: Bool {
        !fromClipboard && imagePNG == nil && extractedPage?.hasRichBody == true
    }

    /// The save keeps the highlighted quote, not the page. Mirrors `captureContent`.
    var savesHighlight: Bool {
        contentScope == .highlight && hasHighlight
    }

    /// The save keeps the extracted page body as its content. Mirrors `captureContent`.
    var savesExtractedPage: Bool {
        hasRichExtraction && !savesHighlight && !isYouTubeSource && previewKind != .video
    }

    /// `#tags` typed inline in the intent, in order, without duplicates.
    var inlineTags: [String] {
        var seen = Set<String>()
        return intent.split(whereSeparator: \.isWhitespace).compactMap { token in
            guard token.hasPrefix("#") else { return nil }
            let tag = token.dropFirst()
                .trimmingCharacters(in: CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-_")).inverted)
                .lowercased()
            return tag.isEmpty || !seen.insert(tag).inserted ? nil : tag
        }
    }

    /// The intent with its `#tags` removed, as it is saved.
    var cleanIntent: String {
        intent.split(whereSeparator: \.isWhitespace)
            .filter { !($0.hasPrefix("#") && $0.count > 1) }
            .joined(separator: " ")
    }

    var canSave: Bool {
        guard !isSaving else { return false }
        return hasPreviewCard
            || hasHighlight
            || hasRichExtraction
            || !cleanIntent.isEmpty
            || !note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var spaceMenuTitle: String {
        if let selectedSpace { return spaceName(selectedSpace) }
        if let suggested = preview?.suggestedSpace { return "Auto → \(spaceName(suggested))" }
        return "Auto"
    }

    func spaceName(_ slug: String) -> String {
        client.status?.spaceName(for: slug) ?? Format.titleCase(slug: slug)
    }

    /// A lone URL typed or pasted into the note becomes the capture's source.
    func noteChanged() {
        guard sourceURL == nil, imagePNG == nil else { return }
        let trimmed = note.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.contains(where: \.isWhitespace),
              trimmed.hasPrefix("http://") || trimmed.hasPrefix("https://"),
              URL(string: trimmed)?.host?.contains(".") == true
        else { return }
        sourceURL = trimmed
        note = ""
        clearExtraction()
        refreshPreview()
    }

    func removeSource() {
        previewTask?.cancel()
        imagePNG = nil
        sourceURL = nil
        preview = nil
        isLoadingPreview = false
        clearExtraction()
        // With the page gone, a highlight is all that is left to save.
        if hasHighlight { contentScope = .highlight }
    }

    func clearHighlight() {
        selectedText = nil
        contentScope = .fullPage
        hasDismissedHighlight = true
    }

    func attachImage(_ png: Data, sourceApp: String) {
        previewTask?.cancel()
        imagePNG = png
        self.sourceApp = sourceApp
        sourceURL = nil
        preview = nil
        isLoadingPreview = false
        clearExtraction()
        selectedText = nil
        contentScope = .fullPage
    }

    /// Stops in-flight work when the HUD closes.
    func cancelBackgroundWork() {
        isDismissed = true
        previewTask?.cancel()
        searchTask?.cancel()
        extractionTask?.cancel()
        ocrTask?.cancel()
    }

    // MARK: - Screenshot OCR

    private func resetOCR() {
        ocrTask?.cancel()
        ocrTask = nil
        ocrText = nil
        isOCRFinished = false
        ocrGeneration += 1
    }

    /// Reads the text in the current image in the background, so it can ride along with the save.
    private func startOCR() {
        resetOCR()
        guard let png = imagePNG else { return }
        let generation = ocrGeneration
        ocrTask = Task { [weak self] in
            let text = await ScreenshotOCR.recognizeText(png: png)
            if let self, self.ocrGeneration == generation, !Task.isCancelled {
                self.ocrText = text
                self.isOCRFinished = true
            }
            return text
        }
    }

    // MARK: - Page extraction

    /// Reads the page body in the background. The HUD is already on screen and stays usable.
    private func startPageExtraction() {
        guard !hasStartedExtraction, imagePNG == nil, let target = extractionTarget else { return }
        hasStartedExtraction = true
        isExtractingPage = true
        let url = sourceURL
        extractionTask = Task { [weak self] in
            let page = await PageExtractor.extract(pid: target.pid, bundleID: target.bundleID, url: url)
            guard !Task.isCancelled, let self else { return }
            self.applyExtraction(page, extractedFrom: url)
        }
    }

    private func applyExtraction(_ page: ExtractedPageContext, extractedFrom url: String?) {
        isExtractingPage = false
        // The source changed while extraction ran; this page no longer matches it.
        guard sourceURL == url, imagePNG == nil, page.source != .none else { return }
        withAnimation(.easeOut(duration: 0.18)) {
            extractedPage = page
            if !hasHighlight, !hasDismissedHighlight, let selection = page.selectedText {
                selectedText = selection
                contentScope = .highlight
            }
        }
    }

    private func clearExtraction() {
        extractionTask?.cancel()
        extractedPage = nil
        isExtractingPage = false
    }

    func attachClipboardImage() {
        guard let png = ContextGrabber.clipboardImagePNG() else {
            errorMessage = "No image on the clipboard"
            return
        }
        errorMessage = nil
        attachImage(png, sourceApp: GrabbedContext.clipboardImageSource)
    }

    private func decodeImage() {
        guard let png = imagePNG else {
            imagePreview = nil
            imageInfo = ""
            return
        }
        imagePreview = NSImage(data: png)
        var parts: [String] = []
        if let rep = NSBitmapImageRep(data: png) {
            parts.append("\(rep.pixelsWide) × \(rep.pixelsHigh)")
        }
        parts.append(Format.byteCount(png.count))
        imageInfo = parts.joined(separator: "  ·  ")
    }

    private func refreshPreview() {
        previewTask?.cancel()
        guard imagePNG == nil, let url = sourceURL else { return }
        isLoadingPreview = true
        previewTask = Task { [weak self] in
            let fetched = try? await self?.client.fetchPreview(url: url)
            guard !Task.isCancelled, let self else { return }
            withAnimation(.easeOut(duration: 0.18)) {
                self.preview = fetched
                self.isLoadingPreview = false
            }
        }
    }

    func save() {
        guard canSave else { return }
        isSaving = true
        errorMessage = nil

        let noteText = note.trimmingCharacters(in: .whitespacesAndNewlines)
        let intentText = cleanIntent
        let sourceURL = effectiveSourceURL
        let fallbackContent = sourceURL ?? (intentText.isEmpty ? "Screenshot" : intentText)
        let (content, skipEnrich) = captureContent(note: noteText, fallback: fallbackContent)
        // OCR usually finishes while the intent is typed and goes in the same request. If it is
        // still running, the save doesn't wait: the client patches the text in once it's ready.
        let hasImage = imagePNG != nil
        let pendingOCR = hasImage && !isOCRFinished ? ocrTask : nil
        if pendingOCR != nil { ocrTask = nil }
        let payload = CaptureRequestPayload(
            content: content,
            intent: intentText,
            title: preview?.title ?? extractedPage?.title ?? pageTitle,
            author: preview?.author ?? extractedPage?.author,
            sourceUrl: sourceURL,
            thumbnailUrl: preview?.thumbnailURL ?? extractedPage?.thumbnailURL,
            space: selectedSpace,
            captureType: imagePNG != nil
                ? CaptureKind.screenshot.apiValue
                : preview?.captureType ?? extractedPage?.captureTypeHint,
            tags: inlineTags,
            attachmentBase64: imagePNG?.base64EncodedString(),
            attachmentExt: imagePNG != nil ? "png" : nil,
            skipEnrich: skipEnrich,
            asyncEnrich: skipEnrich ? nil : true,
            ocrText: hasImage ? ocrText : nil
        )

        Task {
            do {
                let saved = try await client.submitCapture(payload)
                if let pendingOCR {
                    client.attachOCRText(toCapture: saved.frontmatter.id, from: pendingOCR)
                }
                withAnimation(.spring(response: 0.32, dampingFraction: 0.72)) {
                    toast = HUDToast(message: "Saved to \(spaceName(saved.frontmatter.space))")
                }
                try? await Task.sleep(for: .milliseconds(800))
                onDismiss()
            } catch {
                isSaving = false
                errorMessage = error.localizedDescription
                // Keep the recognition for a retry while the HUD is still open; cancel if dismissed.
                if isDismissed {
                    pendingOCR?.cancel()
                } else if let pendingOCR, ocrTask == nil, imagePNG != nil {
                    ocrTask = pendingOCR
                }
            }
        }
    }

    /// What to save as `content`, and whether the daemon must keep it as is.
    /// - Highlight: the quote, after the note if there is one. Kept as is.
    /// - YouTube: the note or link. The daemon fetches the transcript.
    /// - Page with a rich extracted body: note plus body. Kept as is, so text behind
    ///   a login or paywall isn't replaced by what an anonymous fetch sees.
    /// - Anything else: the note or link, enriched by the daemon.
    private func captureContent(note: String, fallback: String) -> (content: String, skipEnrich: Bool) {
        if imagePNG != nil {
            return (note.isEmpty ? fallback : note, false)
        }
        if contentScope == .highlight, let quote = PageExtractor.nonEmpty(selectedText) {
            return (note.isEmpty ? quote : "\(note)\n\n\(Self.blockquote(quote))", true)
        }
        if isYouTubeSource || previewKind == .video {
            return (note.isEmpty ? fallback : note, false)
        }
        if hasRichExtraction, let body = extractedPage?.bodyMarkdown {
            return (note.isEmpty ? body : "\(note)\n\n\(body)", true)
        }
        return (note.isEmpty ? fallback : note, false)
    }

    private static func blockquote(_ text: String) -> String {
        text.split(separator: "\n", omittingEmptySubsequences: false)
            .map { $0.isEmpty ? ">" : "> \($0)" }
            .joined(separator: "\n")
    }

    // MARK: - Recall

    var selectedHit: SearchHit? {
        results.first { $0.id == selectedID }
    }

    func queryChanged() {
        loadResults(debounced: true)
    }

    /// An empty query lists the most recent captures.
    private func loadResults(debounced: Bool) {
        searchTask?.cancel()
        let text = query.trimmingCharacters(in: .whitespacesAndNewlines)
        isSearching = true
        searchTask = Task { [weak self] in
            if debounced, !text.isEmpty {
                try? await Task.sleep(for: .milliseconds(110))
            }
            guard !Task.isCancelled, let self else { return }
            let hits = (try? await self.client.fetchCaptures(CaptureQuery(text: text, limit: 40))) ?? []
            guard !Task.isCancelled else { return }
            self.results = hits
            self.selectedID = hits.first?.id
            self.isSearching = false
            self.hasLoadedResults = true
        }
    }

    func moveSelection(by offset: Int) {
        guard !results.isEmpty else { return }
        let current = results.firstIndex { $0.id == selectedID } ?? -1
        let next = min(max(current + offset, 0), results.count - 1)
        selectedID = results[next].id
    }

    /// Opens the source URL. A capture without one is copied instead.
    func openSelected() {
        guard let hit = selectedHit else { return }
        if let url = hit.webURL {
            NSWorkspace.shared.open(url)
            onDismiss()
        } else {
            copySelected()
        }
    }

    func copySelected() {
        guard let hit = selectedHit, toast == nil else { return }
        Clipboard.copy(AgentMarkdown.block(for: hit))
        withAnimation(.spring(response: 0.32, dampingFraction: 0.72)) {
            toast = HUDToast(message: "Copied")
        }
        Task {
            try? await Task.sleep(for: .milliseconds(650))
            onDismiss()
        }
    }

    func openSelectedInApp() {
        guard let hit = selectedHit else { return }
        onDismiss()
        onOpenInApp(hit.id)
    }
}
