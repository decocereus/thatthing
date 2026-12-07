import AppKit
import SwiftUI

/// Capture mode: a live preview of what is being saved, the intent as the hero field,
/// a compact note, and the action bar.
struct HUDCaptureView: View {
    @ObservedObject var model: HUDModel

    private enum Field: Hashable { case intent, note }
    @FocusState private var focus: Field?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if model.hasPreviewCard {
                CapturePreviewCard(model: model)
                    .transition(.opacity.combined(with: .move(edge: .top)))
            } else if showsDocumentCard {
                DocumentPreviewCard(model: model)
                    .transition(.opacity.combined(with: .move(edge: .top)))
            }
            if model.hasHighlight {
                HighlightCard(model: model)
                    .transition(.opacity.combined(with: .move(edge: .top)))
            }
            intentField
            if !model.inlineTags.isEmpty {
                FlowLayout(spacing: 5, lineSpacing: 5) {
                    ForEach(model.inlineTags, id: \.self) { tag in
                        TagChip(tag: tag, tint: Theme.accent)
                    }
                }
                .padding(.leading, 28)
                .transition(.opacity)
            }
            noteField
            actionBar
        }
        .padding(.horizontal, 16)
        .padding(.top, 4)
        .padding(.bottom, 14)
        .fixedSize(horizontal: false, vertical: true)
        .background {
            GeometryReader { proxy in
                Color.clear
                    .onAppear { model.captureBodyHeight = proxy.size.height }
                    .onChange(of: proxy.size.height) { _, height in
                        model.captureBodyHeight = height
                    }
            }
        }
        .disabled(model.isSaving)
        .animation(.easeOut(duration: 0.16), value: model.hasPreviewCard)
        .animation(.easeOut(duration: 0.16), value: showsDocumentCard)
        .animation(.easeOut(duration: 0.16), value: model.hasHighlight)
        .animation(.easeOut(duration: 0.16), value: model.contentScope)
        .animation(.easeOut(duration: 0.14), value: model.inlineTags)
        .onAppear(perform: focusIntent)
        .onChange(of: model.imagePNG) { _, _ in focusIntent() }
        .onChange(of: model.note) { _, _ in model.noteChanged() }
    }

    /// Text read from an app with no URL (a note, a PDF, a document window) gets its own card,
    /// so it is visible what Save will keep.
    private var showsDocumentCard: Bool {
        !model.hasPreviewCard && model.savesExtractedPage
    }

    /// The panel becomes key a moment after the view appears; focus has to wait for it.
    private func focusIntent() {
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) {
            focus = .intent
        }
    }

    private var intentField: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: "sparkles")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(Theme.accent)
                .frame(width: 18)
            TextField(
                "Why save this? When should your agents surface it?",
                text: $model.intent,
                axis: .vertical
            )
            .textFieldStyle(.plain)
            .font(.system(size: 20, weight: .medium))
            .lineLimit(1...3)
            .focused($focus, equals: .intent)
        }
        .padding(.vertical, 4)
    }

    private var noteField: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "text.alignleft")
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(.tertiary)
            TextField(
                model.savesHighlight ? "Add a note about this quote" : "Add a note, a quote, or a link",
                text: $model.note,
                axis: .vertical
            )
                .textFieldStyle(.plain)
                .font(.system(size: 12.5))
                .foregroundStyle(.primary.opacity(0.8))
                .lineLimit(focus == .note ? 1...5 : 1...2)
                .focused($focus, equals: .note)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(Color.primary.opacity(0.055), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(focus == .note ? Theme.accent.opacity(0.5) : .clear, lineWidth: 1)
        }
        .contentShape(Rectangle())
        .onTapGesture { focus = .note }
    }

    private var actionBar: some View {
        HStack(spacing: 8) {
            PillMenu(
                title: model.spaceMenuTitle,
                symbol: model.selectedSpace == nil ? "wand.and.stars" : Theme.spaceSymbol(model.selectedSpace ?? ""),
                isHighlighted: model.selectedSpace == nil && model.preview?.suggestedSpace != nil
            ) {
                Button {
                    model.selectedSpace = nil
                } label: {
                    Label(
                        model.preview?.suggestedSpace.map { "Auto → \(model.spaceName($0))" } ?? "Auto (Engram decides)",
                        systemImage: "wand.and.stars"
                    )
                }
                Divider()
                ForEach(model.client.status?.spaceCounts ?? []) { space in
                    Button {
                        model.selectedSpace = space.slug
                    } label: {
                        Label(space.name, systemImage: Theme.spaceSymbol(space.slug))
                    }
                }
            }
            .help("Choose the space this capture is filed under")

            if model.imagePNG == nil {
                IconButton(
                    symbol: "camera.viewfinder", help: "Capture a region of the screen", size: 24,
                    action: model.onRequestScreenshot
                )
                IconButton(
                    symbol: "doc.on.clipboard", help: "Attach the image on the clipboard", size: 24,
                    action: model.attachClipboardImage
                )
            }

            Spacer(minLength: 8)

            if let error = model.errorMessage {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Theme.danger)
                    .lineLimit(1)
                    .help(error)
            } else {
                Text("Type #tags inline")
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
            }

            Button(action: model.onDismiss) {
                KeyCap("esc")
            }
            .buttonStyle(.plain)
            .help("Close")

            Button(action: model.save) {
                HStack(spacing: 6) {
                    if model.isSaving {
                        ProgressView().controlSize(.small).scaleEffect(0.7).frame(width: 12, height: 12)
                    }
                    Text(model.isSaving ? "Saving" : "Save")
                    Text("↵").opacity(0.7)
                }
            }
            .buttonStyle(PrimaryButtonStyle())
            .disabled(!model.canSave)
        }
    }
}

/// Shows what the capture will look like before it is saved: a resolved link or an image.
private struct CapturePreviewCard: View {
    @ObservedObject var model: HUDModel

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            thumbnail
                .frame(width: 116, height: 68)

            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 6) {
                    TypeBadge(kind: model.previewKind)
                    if let secs = model.playbackTimestampSecs {
                        TimestampPill(seconds: secs, isOn: $model.includeTimestamp)
                            .transition(.opacity.combined(with: .scale(scale: 0.9, anchor: .leading)))
                    }
                    if let existing = model.preview?.alreadySavedID {
                        Button {
                            model.onDismiss()
                            model.onOpenInApp(existing)
                        } label: {
                            Label("Already in vault", systemImage: "checkmark.seal.fill")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(Theme.amber)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2.5)
                                .background(Theme.amber.opacity(0.15), in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .help("Open the saved capture in Engram")
                    }
                    if model.savesExtractedPage {
                        CapturedPill(
                            text: "Page captured · \(model.extractionSizeLabel)",
                            help: "Read from the open page in \(model.sourceApp), so text behind a login is saved too"
                        )
                        .transition(.opacity)
                    }
                    if model.isLoadingPreview || isReadingPage {
                        ProgressView().controlSize(.small).scaleEffect(0.6).frame(width: 12, height: 12)
                    }
                    if isReadingPage, !model.isLoadingPreview, !model.isYouTubeSource {
                        Text("Reading page…")
                            .font(.system(size: 10.5))
                            .foregroundStyle(.tertiary)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 0)
                    IconButton(symbol: "xmark", help: "Remove from this capture", size: 20, action: model.removeSource)
                }

                Text(title)
                    .font(.system(size: 13.5, weight: .semibold))
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)

                Text(subtitle)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        }
        .padding(8)
        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
        }
    }

    /// The page body is still being read from the browser.
    private var isReadingPage: Bool {
        model.isExtractingPage && !model.hasRichExtraction && model.imagePNG == nil
    }

    @ViewBuilder
    private var thumbnail: some View {
        if let image = model.imagePreview {
            Color.black.opacity(0.18)
                .overlay {
                    Image(nsImage: image)
                        .resizable()
                        .interpolation(.high)
                        .aspectRatio(contentMode: .fit)
                }
                .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.thumbnail, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: Theme.Radius.thumbnail, style: .continuous)
                        .strokeBorder(Color.primary.opacity(0.12), lineWidth: 0.5)
                }
        } else {
            Thumbnail(
                url: model.preview?.thumbnailURL.flatMap { URL(string: $0) },
                kind: model.previewKind,
                duration: model.preview?.durationSecs
            )
        }
    }

    private var title: String {
        if model.imagePNG != nil {
            return model.sourceApp == GrabbedContext.clipboardImageSource ? "Image from the clipboard" : model.sourceApp
        }
        return model.preview?.title ?? model.pageTitle ?? model.sourceURL ?? ""
    }

    private var subtitle: String {
        if model.imagePNG != nil {
            return model.imageInfo
        }
        let parts = [model.preview?.author, model.sourceHost].compactMap { $0 }
        return parts.isEmpty ? (model.sourceURL ?? "") : parts.joined(separator: "  ·  ")
    }
}

/// Text read from an app that has no URL. Stands in for the link preview.
private struct DocumentPreviewCard: View {
    @ObservedObject var model: HUDModel

    var body: some View {
        HStack(spacing: 10) {
            icon.frame(width: 30, height: 30)

            VStack(alignment: .leading, spacing: 3.5) {
                Text(title)
                    .font(.system(size: 13.5, weight: .semibold))
                    .lineLimit(1)
                    .truncationMode(.middle)
                HStack(spacing: 6) {
                    CapturedPill(
                        text: "Captured · \(model.extractionSizeLabel)",
                        help: "Read from the open window in \(model.sourceApp)"
                    )
                    if title != model.sourceApp {
                        Text("from \(model.sourceApp)")
                            .font(.system(size: 11))
                            .foregroundStyle(.tertiary)
                            .lineLimit(1)
                    }
                }
            }

            Spacer(minLength: 0)
            IconButton(symbol: "xmark", help: "Remove from this capture", size: 20, action: model.removeSource)
        }
        .padding(8)
        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
        }
    }

    private var title: String {
        PageExtractor.nonEmpty(model.pageTitle)
            ?? PageExtractor.nonEmpty(model.extractedPage?.title)
            ?? model.sourceApp
    }

    @ViewBuilder
    private var icon: some View {
        if let appIcon = model.sourceAppIcon {
            Image(nsImage: appIcon)
                .resizable()
                .interpolation(.high)
        } else {
            let tint = CaptureKind.article.color
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(tint.opacity(0.16))
                .overlay {
                    Image(systemName: "doc.text.fill")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(tint.opacity(0.8))
                }
        }
    }
}

/// The highlighted quote. When a page came with it, the header picks which of the two is saved.
private struct HighlightCard: View {
    @ObservedObject var model: HUDModel

    var body: some View {
        let isSaved = model.savesHighlight
        HStack(alignment: .top, spacing: 9) {
            RoundedRectangle(cornerRadius: 1.5)
                .fill(isSaved ? Theme.amber : Color.primary.opacity(0.16))
                .frame(width: 2.5)

            VStack(alignment: .leading, spacing: 5) {
                header
                Text(quotePreview)
                    .font(.system(size: 12.5).italic())
                    .foregroundStyle(.primary.opacity(isSaved ? 0.86 : 0.38))
                    .lineSpacing(1.5)
                    .lineLimit(isSaved ? 3 : 1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
                    .help(isSaved ? "" : "Switch to Highlight to save only this quote")
            }
        }
        .padding(.leading, 10)
        .padding(.trailing, 8)
        .padding(.vertical, 8)
        .fixedSize(horizontal: false, vertical: true)
        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.08), lineWidth: 1)
        }
    }

    /// The toggle only appears when there is a page to save in place of the quote.
    private var canChooseScope: Bool {
        model.sourceURL != nil || model.hasRichExtraction
    }

    private var header: some View {
        HStack(spacing: 7) {
            if canChooseScope {
                ScopeToggle(scope: $model.contentScope)
                    .transition(.opacity)
            } else {
                HStack(spacing: 3.5) {
                    Image(systemName: "highlighter").font(.system(size: 8.5, weight: .semibold))
                    Text("HIGHLIGHT")
                        .font(.system(size: 9.5, weight: .bold))
                        .tracking(0.5)
                }
                .foregroundStyle(Theme.amber)
                .padding(.horizontal, 6)
                .padding(.vertical, 2.5)
                .background(Theme.amber.opacity(0.14), in: Capsule())
                .fixedSize()
                .transition(.opacity)
            }

            Text(model.savesHighlight ? "\(CompactCount.string(quoteLength)) chars" : "Saving the full page")
                .font(.system(size: 10.5, weight: .medium).monospacedDigit())
                .foregroundStyle(.tertiary)
                .lineLimit(1)

            Spacer(minLength: 0)
            IconButton(symbol: "xmark", help: "Remove the highlight", size: 20, action: model.clearHighlight)
        }
        .frame(height: 22)
    }

    private var quoteLength: Int {
        PageExtractor.nonEmpty(model.selectedText)?.count ?? 0
    }

    /// The start of the quote on one run of text, so line breaks don't use up the three lines.
    private var quotePreview: String {
        (model.selectedText ?? "").prefix(600)
            .split(whereSeparator: \.isWhitespace)
            .joined(separator: " ")
    }
}

/// The two-way switch between saving the quote and saving the page.
private struct ScopeToggle: View {
    @Binding var scope: CaptureContentScope
    @Namespace private var selection

    var body: some View {
        HStack(spacing: 1) {
            segment(
                .highlight, title: "Highlight", symbol: "highlighter", tint: Theme.amber,
                help: "Save only the highlighted quote"
            )
            segment(
                .fullPage, title: "Full Page", symbol: "doc.text.fill", tint: Theme.success,
                help: "Save the whole page"
            )
        }
        .padding(2)
        .background(Color.primary.opacity(0.07), in: Capsule())
        .fixedSize()
    }

    private func segment(
        _ value: CaptureContentScope, title: String, symbol: String, tint: Color, help: String
    ) -> some View {
        let isOn = scope == value
        return Button {
            scope = value
        } label: {
            HStack(spacing: 4) {
                Image(systemName: symbol)
                    .font(.system(size: 8.5, weight: .semibold))
                    .foregroundStyle(isOn ? tint : Color.secondary)
                Text(title)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(isOn ? Color.primary : Color.secondary)
            }
            .padding(.horizontal, 8)
            .frame(height: 18)
            .background {
                if isOn {
                    Capsule()
                        .fill(Color.primary.opacity(0.13))
                        .matchedGeometryEffect(id: "scope", in: selection)
                }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .help(help)
        .accessibilityAddTraits(isOn ? .isSelected : [])
        .animation(.spring(response: 0.28, dampingFraction: 0.82), value: scope)
    }
}

/// The YouTube playback position. Click to choose whether the saved link starts there.
private struct TimestampPill: View {
    let seconds: Int
    @Binding var isOn: Bool

    @State private var isHovered = false

    var body: some View {
        let stamp = Format.duration(seconds)
        let tint = CaptureKind.video.color
        Button {
            isOn.toggle()
        } label: {
            HStack(spacing: 3) {
                Image(systemName: "clock").font(.system(size: 8.5, weight: .bold))
                Text("at \(stamp)")
                    .font(.system(size: 10, weight: .semibold).monospacedDigit())
                    .strikethrough(!isOn)
            }
            .foregroundStyle(isOn ? tint : Color.primary.opacity(isHovered ? 0.6 : 0.4))
            .padding(.horizontal, 6)
            .padding(.vertical, 2.5)
            .background(isOn ? tint.opacity(isHovered ? 0.2 : 0.14) : Theme.subtleFill, in: Capsule())
            .overlay {
                Capsule().strokeBorder(isOn ? tint.opacity(0.32) : .clear, lineWidth: 0.75)
            }
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .fixedSize()
        .onHover { isHovered = $0 }
        .help(isOn
            ? "Saves YouTube link at \(stamp) — click to save from start"
            : "Click to include \(stamp) timestamp")
        .accessibilityLabel("Start the saved link at \(stamp)")
        .accessibilityAddTraits(isOn ? .isSelected : [])
        .animation(.easeOut(duration: 0.12), value: isOn)
        .animation(.easeOut(duration: 0.1), value: isHovered)
    }
}

/// Confirms that the page text itself is in the capture.
private struct CapturedPill: View {
    let text: String
    let help: String

    var body: some View {
        HStack(spacing: 3.5) {
            Image(systemName: "doc.text.fill").font(.system(size: 8.5, weight: .semibold))
            Text(text)
                .font(.system(size: 10, weight: .semibold).monospacedDigit())
                .lineLimit(1)
        }
        .foregroundStyle(Theme.success)
        .padding(.horizontal, 6)
        .padding(.vertical, 2.5)
        .background(Theme.success.opacity(0.13), in: Capsule())
        .help(help)
    }
}

private enum CompactCount {
    /// `420` below a thousand, then `1.4k`, then `12k`.
    static func string(_ count: Int) -> String {
        guard count >= 1000 else { return "\(count)" }
        let tenths = (Double(count) / 100).rounded() / 10
        if tenths >= 10 || tenths == tenths.rounded() {
            return "\(Int(tenths.rounded()))k"
        }
        return String(format: "%.1fk", tenths)
    }
}

private extension HUDModel {
    /// `1.4k words`. Text with too few word breaks to count is sized in characters.
    var extractionSizeLabel: String {
        if extractedWordCount >= 40 {
            return "\(CompactCount.string(extractedWordCount)) words"
        }
        return "\(CompactCount.string(extractedPage?.bodyMarkdown?.count ?? 0)) chars"
    }
}
