import SwiftUI

extension MainTab {
    fileprivate var symbol: String {
        switch self {
        case .ask: "bubble.left"
        case .brain: "point.3.connected.trianglepath.dotted"
        case .library: "books.vertical"
        }
    }
}

struct WorkspaceSidebar: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @Binding var isVisible: Bool

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Spacer()
                SidebarToggle(isVisible: $isVisible)
            }
            .frame(height: ShellMetrics.barHeight)
            .background(BarDragArea())

            VStack(spacing: 3) {
                ForEach([MainTab.ask, .library, .brain]) { tab in
                    let selected = app.tab == tab
                    Button {
                        app.tab = tab
                    } label: {
                        HStack(spacing: 11) {
                            Image(systemName: tab.symbol)
                                .font(.system(size: 14, weight: .medium))
                                .frame(width: 18)
                            Text(tab.title)
                            Spacer()
                        }
                        .textStyle(.bodyMedium, selected ? Palette.text : Palette.text2)
                        .padding(.horizontal, 11)
                        .frame(height: 35)
                        .background {
                            if selected {
                                RoundedRectangle(cornerRadius: 8, style: .continuous).fill(Palette.selection)
                            }
                        }
                    }
                    .buttonStyle(PlainPressStyle())
                    .hoverRow(radius: 8)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            .padding(.top, 8)

            Group {
                if app.tab == .library {
                    LibraryFilters(app: app, client: client)
                } else {
                    RecentSaves(app: app, model: app.ask)
                }
            }
            .padding(.top, 26)
            Spacer(minLength: 10)

            HStack {
                Button {
                    app.openSettings(nil)
                } label: {
                    Image(systemName: "gearshape")
                        .font(.system(size: 15))
                        .foregroundStyle(Palette.text2)
                        .frame(width: 32, height: 32)
                }
                .buttonStyle(PlainPressStyle())
                .hoverRow(radius: 7)
                .accessibilityLabel("Settings")
                .help("Settings (⌘,)")
                Spacer()
                Button {
                    app.openSettings(.sync)
                } label: {
                    SyncBadge(client: client)
                        .padding(.horizontal, 8)
                        .frame(height: 30)
                }
                .buttonStyle(PlainPressStyle())
                .hoverRow(radius: 7)
            }
            .padding(.bottom, 12)
        }
        .padding(.horizontal, 11)
        .background(Palette.sidebar)
        .hairline(.trailing)
    }
}

private struct RecentSaves: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        if !model.recent.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Text("Recent saves")
                    .textStyle(.label, Palette.text3)
                    .padding(.leading, 11)
                ScrollView {
                    VStack(spacing: 1) {
                        ForEach(model.recent) { hit in
                            Button {
                                app.reveal(captureID: hit.id)
                            } label: {
                                HStack(spacing: 10) {
                                    KindIcon(kind: LibraryKind(type: hit.type), size: 13, color: Palette.text3)
                                        .frame(width: 18)
                                    Text(hit.displayTitle)
                                        .textStyle(.body, Palette.text2)
                                        .lineLimit(1)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                }
                                .padding(.horizontal, 10)
                                .frame(height: 32)
                            }
                            .buttonStyle(PlainPressStyle())
                            .hoverRow(radius: 7)
                            .help(hit.saveTooltip(in: app))
                            .accessibilityHint(hit.saveTooltip(in: app))
                            .contextMenu { CaptureMenu(app: app, hit: hit) }
                        }
                    }
                }
                .scrollIndicators(.never)
            }
        }
    }
}

struct WorkspaceToolbar: View {
    @ObservedObject var app: AppModel
    @Binding var sidebarVisible: Bool

    var body: some View {
        HStack(spacing: 8) {
            if !sidebarVisible {
                SidebarToggle(isVisible: $sidebarVisible)
                    .padding(.leading, 82)
                Menu {
                    ForEach(MainTab.allCases) { tab in
                        Button(tab.title) { app.tab = tab }
                    }
                    if app.tab == .library {
                        Divider()
                        ForEach(LibraryKind.allCases) { kind in
                            Button(kind.title) { app.filterLibrary(by: kind) }
                        }
                    }
                    Divider()
                    Button("Settings…") { app.openSettings(nil) }
                } label: {
                    Text(app.tab == .library && app.libraryKind != .all ? app.libraryKind.title : app.tab.title).textStyle(.bodyMedium)
                }
                .menuStyle(.borderlessButton)
                .fixedSize()
            } else if app.tab == .library {
                Text(app.libraryKind == .all ? "All saves" : app.libraryKind.title)
                    .textStyle(.heading)
                    .padding(.leading, 22)
            }
            Spacer()
            Button {
                app.openCapture()
            } label: {
                HStack(spacing: 7) {
                    Image(systemName: "square.and.pencil")
                        .font(.system(size: 14))
                    Text("New capture").textStyle(.secondary, Palette.text2)
                }
                .foregroundStyle(Palette.text2)
                .padding(.horizontal, 9)
                .frame(height: 30)
            }
            .buttonStyle(PlainPressStyle())
            .hoverRow(radius: 7)
            .help("New capture (⌘N)")
        }
        .padding(.trailing, 13)
        .frame(height: ShellMetrics.barHeight)
        .background(BarDragArea())
    }
}

private struct SidebarToggle: View {
    @Binding var isVisible: Bool

    var body: some View {
        Button {
            withAnimation(Motion.reduceMotion ? nil : Motion.shift) { isVisible.toggle() }
        } label: {
            Image(systemName: "sidebar.left")
                .font(.system(size: 15))
                .foregroundStyle(Palette.text2)
                .frame(width: 30, height: 30)
        }
        .buttonStyle(PlainPressStyle())
        .hoverRow(radius: 7)
        .keyboardShortcut("s", modifiers: [.control, .command])
        .accessibilityLabel(isVisible ? "Hide sidebar" : "Show sidebar")
        .help(isVisible ? "Hide sidebar (⌃⌘S)" : "Show sidebar (⌃⌘S)")
    }
}

extension SearchHit {
    @MainActor
    func saveTooltip(in app: AppModel) -> String {
        var fields = [app.spaceName(space), When.long(capturedAt)]
        if let handoff = lastHandoff {
            fields.append("Picked up by " + HandoffTarget.named(handoff.harness))
        } else if linkCount > 0 {
            fields.append("\(linkCount) " + (linkCount == 1 ? "connection" : "connections"))
        }
        return displayTitle + "\n" + fields.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}
