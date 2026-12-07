import SwiftUI

struct SidebarView: View {
    @ObservedObject var client: DaemonClient
    @ObservedObject var router: AppRouter
    @Binding var showNewSpace: Bool

    @State private var spacePendingDelete: SpaceCount?
    @State private var deleteError: String?
    @State private var hasAccessibility = ContextGrabber.hasAccessibilityPermission

    private var status: DaemonStatus? { client.status }

    var body: some View {
        VStack(spacing: 0) {
            // The traffic lights own the leading end of this strip; the toggle sits at the far end.
            TitlebarStrip(horizontalPadding: 8) {
                Spacer(minLength: 0)
                SidebarToggleButton(router: router)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 1) {
                    librarySection
                    typesSection
                    spacesSection
                }
                .padding(.horizontal, 8)
                .padding(.bottom, 12)
            }
            .scrollIndicators(.never)
            bottomSection
        }
        .background(VisualEffectBackground(material: .sidebar, blendingMode: .behindWindow))
        .confirmationDialog(
            "Delete the space “\(spacePendingDelete?.name ?? "")”?",
            isPresented: Binding(
                get: { spacePendingDelete != nil },
                set: { if !$0 { spacePendingDelete = nil } }
            ),
            presenting: spacePendingDelete
        ) { space in
            Button("Delete Space", role: .destructive) { delete(space) }
        } message: { space in
            Text(space.count == 0
                ? "The space is empty."
                : "Its \(space.count) \(space.count == 1 ? "capture moves" : "captures move") to the Inbox.")
        }
        .alert("Couldn't delete the space", isPresented: Binding(
            get: { deleteError != nil }, set: { if !$0 { deleteError = nil } }
        )) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(deleteError ?? "")
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            hasAccessibility = ContextGrabber.hasAccessibilityPermission
        }
    }

    // MARK: - Sections

    private var librarySection: some View {
        Group {
            SidebarHeader("Library", isFirst: true)
            row(.all, "All Captures", symbol: "square.stack", count: status?.captureCount)
            row(.pinned, "Pinned", symbol: "pin", count: status?.pinnedCount)
            row(.inbox, "Inbox", symbol: "tray", count: inboxCount, emphasizesCount: inboxCount > 0)
            row(.archived, "Archived", symbol: "archivebox", count: nil)
        }
    }

    private var typesSection: some View {
        Group {
            SidebarHeader("Types")
            ForEach([CaptureKind.video, .article, .tweet, .link, .screenshot, .note]) { kind in
                row(.kind(kind), kind.plural, symbol: kind.symbol, count: status?.count(of: kind))
            }
        }
    }

    private var spacesSection: some View {
        Group {
            SidebarHeader("Spaces") {
                Button {
                    showNewSpace = true
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 10, weight: .semibold))
                        .frame(width: 18, height: 18)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(.tertiary)
                .help("New Space")
            }
            ForEach(userSpaces) { space in
                row(.space(space.slug), space.name, symbol: Theme.spaceSymbol(space.slug), count: space.count)
                    .help(space.description)
                    .contextMenu {
                        Button("Delete Space…", role: .destructive) {
                            spacePendingDelete = space
                        }
                    }
            }
            if userSpaces.isEmpty {
                Button {
                    showNewSpace = true
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "plus")
                            .font(.system(size: 11, weight: .medium))
                            .frame(width: 18)
                        Text("New Space")
                            .font(.system(size: 13))
                        Spacer()
                    }
                    .foregroundStyle(.tertiary)
                    .padding(.horizontal, 8)
                    .frame(height: 28)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
    }

    private var bottomSection: some View {
        VStack(alignment: .leading, spacing: 1) {
            if !hasAccessibility {
                accessibilityCallout
            }
            row(
                .agents, "Connect Agents", symbol: "point.3.connected.trianglepath.dotted",
                count: nil, trailing: connectedNote
            )
            row(
                .sync, "Sync & Vault", symbol: "lock.icloud", count: nil,
                trailing: (status?.sync.pendingChanges ?? 0) > 0 ? "\(status?.sync.pendingChanges ?? 0) pending" : nil,
                trailingTint: Theme.amber
            )
            daemonStatus
        }
        .padding(.horizontal, 8)
        .padding(.top, 8)
        .padding(.bottom, 10)
        .overlay(alignment: .top) {
            Theme.hairline.frame(height: 1)
        }
    }

    /// One row, like its neighbors. The reason for the permission is in the tooltip and the system prompt.
    private var accessibilityCallout: some View {
        SidebarRow(
            title: "Accessibility", symbol: "hand.raised", count: nil,
            emphasizesCount: false, trailing: "Enable", trailingTint: Theme.amber, isSelected: false
        ) {
            ContextGrabber.requestAccessibilityPermission()
        }
        .help("Capture from any app: Accessibility access lets Engram read the URL and selected text in Firefox, Slack, Notion, and PDFs.")
    }

    private var daemonStatus: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(client.isConnected ? Theme.success : Theme.danger)
                .frame(width: 6, height: 6)
                .frame(width: 18)
            Text(client.isConnected ? "Daemon running" : "Daemon offline")
            if let version = status?.version, !version.isEmpty {
                Text("v\(version)").foregroundStyle(.tertiary)
            }
            Spacer()
        }
        .font(.system(size: 11))
        .foregroundStyle(.secondary)
        .padding(.horizontal, 8)
        .frame(height: 24)
        .help(client.lastError ?? client.baseURL.absoluteString)
    }

    // MARK: - Data

    private var inboxCount: Int {
        status?.spaceCounts.first { $0.slug == "inbox" }?.count ?? 0
    }

    private var userSpaces: [SpaceCount] {
        (status?.spaceCounts ?? []).filter { $0.slug != "inbox" }
    }

    private var connectedNote: String? {
        let connected = (client.scan?.harnesses ?? []).filter(\.isEngramConnected).count
        return connected > 0 ? "\(connected) connected" : nil
    }

    private func row(
        _ item: SidebarItem, _ title: String, symbol: String, count: Int?,
        emphasizesCount: Bool = false, trailing: String? = nil, trailingTint: Color? = nil
    ) -> some View {
        SidebarRow(
            title: title, symbol: symbol, count: count,
            emphasizesCount: emphasizesCount, trailing: trailing, trailingTint: trailingTint,
            isSelected: router.sidebar == item
        ) {
            router.sidebar = item
        }
    }

    private func delete(_ space: SpaceCount) {
        Task {
            do {
                try await client.deleteSpace(slug: space.slug)
                if router.sidebar == .space(space.slug) {
                    router.sidebar = .all
                }
            } catch {
                deleteError = error.localizedDescription
            }
        }
    }
}

private struct SidebarHeader<Accessory: View>: View {
    let title: String
    let isFirst: Bool
    @ViewBuilder var accessory: () -> Accessory

    init(_ title: String, isFirst: Bool = false, @ViewBuilder accessory: @escaping () -> Accessory) {
        self.title = title
        self.isFirst = isFirst
        self.accessory = accessory
    }

    var body: some View {
        HStack {
            Text(title)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.tertiary)
            Spacer()
            accessory()
        }
        .padding(.horizontal, 8)
        .frame(height: 22)
        .padding(.top, isFirst ? 2 : 14)
    }
}

extension SidebarHeader where Accessory == EmptyView {
    init(_ title: String, isFirst: Bool = false) {
        self.init(title, isFirst: isFirst) { EmptyView() }
    }
}

private struct SidebarRow: View {
    let title: String
    let symbol: String
    let count: Int?
    let emphasizesCount: Bool
    let trailing: String?
    let trailingTint: Color?
    let isSelected: Bool
    let action: () -> Void

    @State private var isHovered = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: symbol)
                    .font(.system(size: 12.5, weight: .regular))
                    .foregroundStyle(isSelected ? .primary : .secondary)
                    .frame(width: 18)
                Text(title)
                    .font(.system(size: 13, weight: isSelected ? .medium : .regular))
                    .foregroundStyle(.primary.opacity(isSelected ? 1 : 0.86))
                    .lineLimit(1)
                    .layoutPriority(1)
                Spacer(minLength: 4)
                if let trailing {
                    Text(trailing)
                        .font(.system(size: 11))
                        .lineLimit(1)
                        .fixedSize()
                        .foregroundStyle(trailingTint.map(AnyShapeStyle.init) ?? AnyShapeStyle(.tertiary))
                } else if let count, count > 0 {
                    Text("\(count)")
                        .font(.system(size: 11.5, weight: emphasizesCount ? .semibold : .regular).monospacedDigit())
                        .foregroundStyle(emphasizesCount ? AnyShapeStyle(.primary) : AnyShapeStyle(.tertiary))
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 28)
            .background(
                isSelected ? Color.primary.opacity(0.09) : (isHovered ? Color.primary.opacity(0.045) : .clear),
                in: RoundedRectangle(cornerRadius: 6, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered = $0 }
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}
