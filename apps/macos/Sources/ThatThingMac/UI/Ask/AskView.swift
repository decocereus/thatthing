import AppKit
import SwiftUI

struct AskView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @ObservedObject var model: AskModel

    init(app: AppModel, client: DaemonClient) {
        self.app = app
        self.client = client
        self.model = app.ask
    }

    var body: some View {
        Group {
            switch model.phase {
            case .home: AskHome(app: app, model: model)
            case .answer: AnswerView(app: app, model: model)
            }
        }
        .task { await model.loadHarnesses() }
    }
}

private struct AskHome: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        GeometryReader { geo in
            ScrollView {
                VStack(spacing: 0) {
                    ThatThingMark(size: 52)
                    Text("Ask That Thing")
                        .font(Typeface.geist(28, weight: 560))
                        .tracking(-0.95)
                        .foregroundStyle(Palette.text)
                        .padding(.bottom, 24)
                        .accessibilityAddTraits(.isHeader)

                    AskBox(app: app, model: model)
                    if let message = model.recallNotice {
                        Text(message).textStyle(.secondary, Palette.text2).padding(.top, 10)
                    }
                    Group {
                        if model.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                            Suggestions(app: app, model: model)
                        } else {
                            Matches(app: app, model: model)
                        }
                    }
                    .padding(.top, 18)
                }
                .frame(maxWidth: 620)
                .padding(.horizontal, 34)
                .padding(.top, max(16, (geo.size.height - 360) * 0.40))
                .padding(.bottom, 24)
                .frame(maxWidth: .infinity)
            }
        }
    }
}

struct AskBox: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel
    var placeholder = "Search your saves, ask a question, or write a note…"
    var compact = false
    @FocusState private var focused: Bool

    private var hasText: Bool {
        !model.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(spacing: 0) {
            field
                .padding(.horizontal, 7)
                .padding(.top, compact ? 3 : 7)
                .padding(.bottom, compact ? 8 : 22)
            HStack(spacing: 6) {
                if !compact {
                    Button(action: attach) {
                        Image(systemName: "paperclip")
                            .font(.system(size: 15))
                            .foregroundStyle(Palette.text2)
                            .frame(width: 30, height: 30)
                    }
                    .buttonStyle(PlainPressStyle())
                    .hoverRow(radius: 7)
                    .accessibilityLabel("Attach a file")
                    .help("Save an image or file")
                    Rectangle().fill(Palette.line2).frame(width: 1, height: 14)
                }
                HandoffMenu(app: app, model: model)
                if compact || hasText {
                    Menu {
                        if compact && !model.sources.isEmpty {
                            Toggle("Use the previous sources", isOn: $model.usePreviousSources)
                        }
                        Toggle("Include linked saves", isOn: $model.includeRelated)
                    } label: {
                        Text(scopeLabel).textStyle(.secondary, Palette.text2)
                    }
                    .menuStyle(.borderlessButton)
                    .fixedSize()
                    .help("Choose which saves to share with your agent")
                }
                Spacer(minLength: 6)
                if hasText {
                    Button {
                        model.saveThought(app: app)
                    } label: {
                        HStack(spacing: 7) {
                            Text("Save note").textStyle(.secondary, Palette.text2)
                            Text("⌘S").textStyle(.small, Palette.text3)
                        }
                        .padding(.horizontal, 8)
                        .frame(height: 30)
                    }
                    .buttonStyle(PlainPressStyle())
                    .hoverRow(radius: 7)
                    .keyboardShortcut("s", modifiers: .command)
                }
                Button {
                    model.ask(waitingFor: app.pendingDefaultPatch)
                } label: {
                    Image(systemName: "arrow.up")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(hasText ? Palette.ground : Palette.text3)
                        .frame(width: 32, height: 32)
                        .background(Circle().fill(hasText ? Palette.text : Palette.raised))
                }
                .buttonStyle(PlainPressStyle())
                .disabled(!hasText)
                .accessibilityLabel("Ask")
                .help("Ask (↵)")
            }
        }
        .padding(12)
        .background {
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .fill(Palette.panel)
                .overlay {
                    RoundedRectangle(cornerRadius: 18, style: .continuous)
                        .strokeBorder(focused ? Palette.text3.opacity(0.55) : Palette.line2, lineWidth: 1)
                }
                .shadow(color: .black.opacity(0.06), radius: 12, y: 5)
                .shadow(color: .black.opacity(0.035), radius: 2, y: 1)
        }
        .animation(Motion.reduceMotion ? nil : Motion.shift, value: focused)
        .onChange(of: app.focusAskTrigger) { focused = true }
        .onAppear { if !compact { DispatchQueue.main.async { focused = true } } }
    }

    private var field: some View {
        TextField(placeholder, text: $model.text, prompt: Text(placeholder).foregroundColor(Palette.text3), axis: .vertical)
            .textFieldStyle(.plain)
            .font(Typeface.geist(15))
            .tracking(-0.011 * 14)
            .foregroundStyle(Palette.text)
            .lineLimit(1...6)
            .focused($focused)
            .onChange(of: model.text) { if !compact { model.textChanged() } }
            .onSubmit { model.ask(waitingFor: app.pendingDefaultPatch) }
            .onKeyPress(.escape) {
                if model.text.isEmpty { return .ignored }
                model.text = ""
                return .handled
            }
    }

    private var scopeLabel: String {
        let count = compact && model.usePreviousSources ? model.sources.count : model.selectedSources.count
        let scope = count == 0 ? "All saves" : "\(count) selected"
        return model.includeRelated ? scope + " + links" : scope
    }

    private func attach() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.png, .jpeg, .gif, .webP, .pdf]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url, let data = try? Data(contentsOf: url) else { return }
        let note = model.text.trimmingCharacters(in: .whitespacesAndNewlines)
        model.text = ""
        Task {
            do {
                let saved = try await app.client.submitCapture(
                    CaptureRequestPayload(
                        content: note, intent: note, title: url.deletingPathExtension().lastPathComponent,
                        attachmentBase64: data.base64EncodedString(), attachmentExt: url.pathExtension.lowercased()
                    ))
                app.show("Saved \(url.lastPathComponent)", dot: Palette.area(saved.frontmatter.space))
            } catch {
                app.show("Couldn't save: \(error.localizedDescription)")
            }
        }
    }
}

struct HandoffMenu: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        Menu {
            Button("Automatic") {
                app.defaultAgentID = nil
            }
            Divider()
            ForEach(HandoffTarget.allCases) { target in
                Button {
                    app.defaultAgentID = target.rawValue
                } label: {
                    Text(label(for: target))
                }
            }
        } label: {
            HStack(spacing: 6) {
                Text(app.defaultAgentDisplayName).textStyle(.secondary, Palette.text2).lineLimit(1)
                Image(systemName: "chevron.down").font(.system(size: 9, weight: .medium)).foregroundStyle(Palette.text3)
            }
            .padding(.horizontal, 10)
            .frame(height: 30)
            .hoverRow(radius: 7)
            .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .help("Choose which agent to ask")
        .fixedSize()
    }

    private func label(for target: HandoffTarget) -> String {
        guard let status = model.status(of: target) else { return target.name }
        return status.installed ? target.name : "\(target.name) (not found)"
    }
}

private struct Suggestions: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        let items = suggestions
        VStack(alignment: .leading, spacing: 2) {
            if items.isEmpty {
                Text(app.client.isConnected ? "Press ⌘S to save a note or ↵ to ask." : "Waiting for That Thing to connect…")
                    .textStyle(.secondary, Palette.text3)
                    .frame(maxWidth: .infinity)
            }
            ForEach(items, id: \.title) { item in
                Button(action: item.action) {
                    HStack(spacing: 11) {
                        Image(systemName: item.symbol)
                            .font(.system(size: 13))
                            .foregroundStyle(Palette.text3)
                            .frame(width: 18)
                        Text(item.title)
                            .textStyle(.body, Palette.text2)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        Image(systemName: "arrow.up.right")
                            .font(.system(size: 11))
                            .foregroundStyle(Palette.text3)
                    }
                    .padding(.horizontal, 12)
                    .frame(height: 36)
                }
                .buttonStyle(PlainPressStyle())
                .hoverRow(radius: 8)
            }
        }
        .padding(.horizontal, 4)
    }

    private struct Suggestion {
        let title: String
        let symbol: String
        let action: () -> Void
    }

    private var suggestions: [Suggestion] {
        var out: [Suggestion] = []
        if !model.recent.isEmpty {
            out.append(
                Suggestion(title: "Summarize my recent saves", symbol: "clock") {
                    model.text = "What did I save most recently, and what should I do with it?"
                    model.ask(waitingFor: app.pendingDefaultPatch)
                })
        }
        let areas = (app.client.status?.spaceCounts ?? []).filter { $0.slug != "inbox" && $0.count > 0 }
        if let top = areas.max(by: { $0.count < $1.count }) {
            out.append(
                Suggestion(title: "What did I save about \(top.name)?", symbol: "magnifyingglass") {
                    model.text = "What did I save about \(top.name.lowercased())?"
                    model.ask(waitingFor: app.pendingDefaultPatch)
                })
        }
        if let latest = model.recent.first?.space, latest != "inbox" {
            out.append(
                Suggestion(title: "Explore \(app.spaceName(latest)) in Brain", symbol: "point.3.connected.trianglepath.dotted") {
                    app.brainRoot = "space:\(latest)"
                    app.tab = .brain
                })
        }
        return out
    }
}

private struct Matches: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            if model.matches.isEmpty {
                Text("Press ↵ to ask or ⌘S to save a note.")
                    .textStyle(.secondary, Palette.text3)
                    .frame(maxWidth: .infinity)
            } else {
                Text("Matches · Check saves to limit your question").textStyle(.label, Palette.text3)
                    .padding(.horizontal, 12)
                    .padding(.bottom, 6)
                ForEach(model.matches) { hit in
                    HStack(spacing: 6) {
                        Toggle(
                            "Use \(hit.displayTitle)",
                            isOn: Binding(
                                get: { model.selectedSources.contains(hit.id) },
                                set: { selected in
                                    if selected { model.selectedSources.insert(hit.id) } else { model.selectedSources.remove(hit.id) }
                                })
                        )
                        .toggleStyle(.checkbox)
                        .labelsHidden()
                        Button {
                            app.reveal(hit)
                        } label: {
                            HStack(spacing: 10) {
                                KindIcon(kind: LibraryKind(type: hit.type), size: 14)
                                    .frame(width: 18)
                                MatchedPassage(hit: hit)
                                Text(app.spaceName(hit.space))
                                    .textStyle(.secondary, Palette.text3)
                                    .lineLimit(1)
                                    .frame(maxWidth: 110, alignment: .trailing)
                                Text(When.short(hit.capturedAt))
                                    .textStyle(.secondary, Palette.text3)
                                    .monospacedDigit()
                                    .frame(width: 80, alignment: .trailing)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                        }
                        .buttonStyle(PlainPressStyle())
                        .hoverRow(radius: 8)
                        .help(hit.saveTooltip(in: app))
                        .contextMenu { CaptureMenu(app: app, hit: hit) }
                        PassageLink(hit: hit)
                    }
                    .padding(.leading, 10)
                }
            }
        }
    }
}
