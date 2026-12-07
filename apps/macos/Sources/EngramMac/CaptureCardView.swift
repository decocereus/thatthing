import AppKit
import SwiftUI

/// What a card can do. The stream supplies these so the card stays a pure view.
struct CaptureCardActions {
    var select: () -> Void
    var togglePin: () -> Void
    var copyForAgent: () -> Void
    var openURL: () -> Void
    var toggleArchive: () -> Void
    var delete: () -> Void
}

/// One capture in the stream, as a flat list row: source and time, title, the intent, then space and tags.
/// Color is left to the selection bar and the thumbnail; everything else is type.
struct CaptureCardView: View {
    let hit: SearchHit
    let imageURL: URL?
    let spaceName: String
    let showsSpace: Bool
    let showsSnippet: Bool
    let isSelected: Bool
    let showsSeparator: Bool
    let actions: CaptureCardActions

    @State private var isHovered = false

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            metaRow
            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading, spacing: 5) {
                    Text(hit.displayTitle)
                        .font(.system(size: 13.5, weight: .semibold))
                        .lineLimit(2)
                        .lineSpacing(1)
                        .fixedSize(horizontal: false, vertical: true)
                    if hit.hasIntent {
                        Text(hit.intent)
                            .font(Theme.intentFont(size: 12.5))
                            .foregroundStyle(.primary.opacity(0.68))
                            .lineLimit(2)
                            .lineSpacing(1.5)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    if let secondary = secondaryText {
                        Text(secondary)
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                            .lineSpacing(1.5)
                    }
                    if let footer {
                        footer
                            .font(.system(size: 11))
                            .lineLimit(1)
                            .padding(.top, 1)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                // No image, no box: a capture without a picture is a text-only row.
                if let imageURL {
                    RowThumbnail(url: imageURL, duration: hit.durationSecs)
                        .padding(.top, 2)
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 11)
        .background(
            isSelected ? Theme.selectedFill : (isHovered ? Color.primary.opacity(0.035) : .clear),
            in: RoundedRectangle(cornerRadius: Theme.Radius.row, style: .continuous)
        )
        .overlay(alignment: .leading) {
            if isSelected {
                Capsule()
                    .fill(Theme.accent)
                    .frame(width: 2.5)
                    .padding(.vertical, 9)
            }
        }
        .overlay(alignment: .bottom) {
            if showsSeparator, !isHovered {
                Theme.hairline
                    .frame(height: 1)
                    .padding(.horizontal, 12)
            }
        }
        .opacity(hit.isArchived ? 0.6 : 1)
        .contentShape(Rectangle())
        .onTapGesture(perform: actions.select)
        .simultaneousGesture(TapGesture(count: 2).onEnded(actions.openURL))
        .onHover { isHovered = $0 }
        .contextMenu { menu }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }

    /// Source and time. While the pointer is over the row, the time gives way to the quick actions.
    private var metaRow: some View {
        HStack(spacing: 5) {
            Image(systemName: hit.kind.symbol)
                .font(.system(size: 10.5, weight: .regular))
                .foregroundStyle(.tertiary)
                .frame(width: 14, alignment: .leading)
                .help(hit.kind.singular)
            Text(byline ?? hit.kind.singular)
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Spacer(minLength: 6)
            if isHovered {
                hoverActions
            } else {
                if hit.isArchived {
                    Image(systemName: "archivebox")
                        .font(.system(size: 9.5))
                        .foregroundStyle(.tertiary)
                        .help("Archived")
                }
                if hit.pinned {
                    Image(systemName: "pin.fill")
                        .font(.system(size: 9))
                        .foregroundStyle(.secondary)
                        .help("Pinned")
                }
                Text(Format.relative(hit.capturedAt))
                    .font(.system(size: 11.5).monospacedDigit())
                    .foregroundStyle(.tertiary)
                    .fixedSize()
            }
        }
        .frame(height: 18)
    }

    private var hoverActions: some View {
        HStack(spacing: 0) {
            IconButton(
                symbol: hit.pinned ? "pin.slash" : "pin", help: hit.pinned ? "Unpin" : "Pin",
                size: 22, action: actions.togglePin
            )
            IconButton(symbol: "doc.on.doc", help: "Copy for Agent", size: 22, action: actions.copyForAgent)
            if hit.webURL != nil {
                IconButton(symbol: "arrow.up.right", help: "Open URL", size: 22, action: actions.openURL)
            }
        }
        .padding(.trailing, -4)
    }

    /// The space name, then up to three tags, all in one quiet line of text.
    private var footer: Text? {
        var line: Text?
        if showsSpace {
            line = Text(spaceName).foregroundStyle(.secondary)
        }
        let shown = hit.tags.prefix(3)
        if !shown.isEmpty {
            var tags = shown.map { "#\($0)" }.joined(separator: "  ")
            if hit.tags.count > shown.count {
                tags += "  +\(hit.tags.count - shown.count)"
            }
            let tagText = Text(tags).foregroundStyle(.tertiary)
            line = line.map { $0 + Text("   ").foregroundStyle(.tertiary) + tagText } ?? tagText
        }
        return line
    }

    @ViewBuilder
    private var menu: some View {
        Button(hit.pinned ? "Unpin" : "Pin", systemImage: hit.pinned ? "pin.slash" : "pin", action: actions.togglePin)
        Button("Copy for Agent", systemImage: "doc.on.doc", action: actions.copyForAgent)
        if hit.webURL != nil {
            Button("Open URL", systemImage: "arrow.up.right", action: actions.openURL)
        }
        Divider()
        Button(
            hit.isArchived ? "Unarchive" : "Archive",
            systemImage: hit.isArchived ? "tray.and.arrow.up" : "archivebox",
            action: actions.toggleArchive
        )
        Button("Delete…", systemImage: "trash", role: .destructive, action: actions.delete)
    }

    private var byline: String? {
        let parts = [hit.displayDomain, hit.author].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    /// The matched snippet while searching; otherwise the summary when there is no intent to show.
    private var secondaryText: String? {
        let text: String?
        if showsSnippet, !hit.snippet.isEmpty {
            text = hit.snippet
        } else if !hit.hasIntent {
            text = hit.summary ?? (hit.snippet.isEmpty ? nil : hit.snippet)
        } else {
            text = nil
        }
        let trimmed = text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? nil : trimmed
    }
}

/// The image at the trailing edge of a row. It draws nothing at all if the image can't be loaded.
private struct RowThumbnail: View {
    let url: URL
    let duration: Int?

    @State private var image: NSImage?
    @State private var failed = false

    var body: some View {
        if !failed {
            Color.clear
                .frame(width: 88, height: 56)
                .background(Theme.subtleFill)
                .overlay {
                    if let image {
                        Image(nsImage: image)
                            .resizable()
                            .interpolation(.high)
                            .aspectRatio(contentMode: .fill)
                            .transition(.opacity)
                    }
                }
                .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.thumbnail, style: .continuous))
                .overlay(alignment: .bottomTrailing) {
                    if let duration, image != nil {
                        DurationBadge(seconds: duration).padding(3)
                    }
                }
                .overlay {
                    RoundedRectangle(cornerRadius: Theme.Radius.thumbnail, style: .continuous)
                        .strokeBorder(Color.primary.opacity(0.08), lineWidth: 0.5)
                }
                .task(id: url) {
                    if let cached = ImageCache.shared.cached(url) {
                        image = cached
                        return
                    }
                    let loaded = await ImageCache.shared.load(url)
                    guard !Task.isCancelled else { return }
                    if let loaded {
                        withAnimation(.easeOut(duration: 0.15)) { image = loaded }
                    } else {
                        failed = true
                    }
                }
        }
    }
}
