import AppKit
import SwiftUI

/// Ask (home): one centred box for search, questions and saving a thought, then three recent saves.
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
        .task(id: client.revision) { await model.loadRecent() }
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
                    Spacer().frame(height: max(28, geo.size.height * 0.12))
                    Text("What do you need?")
                        .textStyle(.display)
                        .padding(.bottom, 16)
                    AskBox(app: app, model: model)
                        .frame(maxWidth: 540)
                    if model.text.trimmingCharacters(in: .whitespaces).isEmpty {
                        Suggestions(app: app, model: model)
                            .padding(.top, 10)
                    } else {
                        TypingHint()
                            .padding(.top, 10)
                    }
                    SavesList(app: app, model: model)
                        .frame(maxWidth: 760)
                        .padding(.top, 26)
                }
                .padding(.horizontal, 22)
                .frame(maxWidth: .infinity)
                .padding(.bottom, 32)
            }
            .scrollIndicators(.never)
        }
    }
}

/// The ask box (.box): multi-line field, Attach, "Hand off to", send.
struct AskBox: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel
    var placeholder = "Search, ask a question, or save a thought"
    var compact = false
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if compact {
                HStack(spacing: 8) {
                    field.padding(.leading, 14)
                    footerTrailing
                }
                .padding(8)
            } else {
                field
                    .padding(.horizontal, 14)
                    .padding(.top, 13)
                    .padding(.bottom, 20)
                HStack(spacing: 8) {
                    Button {
                        attach()
                    } label: {
                        HStack(spacing: 6) {
                            IconView(.plus, size: 13)
                            Text("Attach")
                        }
                    }
                    .buttonStyle(.outlineSmall)
                    .help("Save an image or file")
                    Spacer(minLength: 8)
                    footerTrailing
                }
                .padding(8)
            }
        }
        .background {
            RoundedRectangle(cornerRadius: Radius.box, style: .continuous)
                .fill(Palette.panel)
                .overlay(
                    RoundedRectangle(cornerRadius: Radius.box, style: .continuous)
                        .strokeBorder(focused ? Palette.text3 : Palette.line2, lineWidth: 1))
        }
        .animation(Motion.shift, value: focused)
        .onChange(of: app.focusAskTrigger) { focused = true }
        .onAppear { if !compact { DispatchQueue.main.async { focused = true } } }
    }

    private var field: some View {
        TextField(placeholder, text: $model.text, axis: .vertical)
            .textFieldStyle(.plain)
            .font(Typeface.geist(14))
            .tracking(-0.011 * 14)
            .foregroundStyle(Palette.text)
            .lineLimit(1...6)
            .focused($focused)
            .onChange(of: model.text) { model.textChanged() }
            .onSubmit { model.ask(waitingFor: app.pendingDefaultPatch) }
            .onKeyPress(.escape) {
                if model.text.isEmpty { return .ignored }
                model.text = ""
                return .handled
            }
            .background {
                Button("") { model.saveThought(app: app) }
                    .keyboardShortcut("s", modifiers: .command)
                    .opacity(0)
            }
    }

    private var footerTrailing: some View {
        HStack(spacing: 8) {
            Text("Hand off to").textStyle(.secondary, Palette.text2)
            HandoffMenu(app: app, model: model)
            Button {
                model.ask(waitingFor: app.pendingDefaultPatch)
            } label: {
                IconView(.up, size: 14, lineWidth: 1.6)
                    .foregroundStyle(Palette.onAccent)
                    .frame(width: 28, height: 28)
                    .background(RoundedRectangle(cornerRadius: Radius.control, style: .continuous).fill(Palette.accent))
            }
            .buttonStyle(PlainPressStyle())
            .disabled(model.text.trimmingCharacters(in: .whitespaces).isEmpty)
            .help("Ask (↵)")
        }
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
                Text(app.defaultAgentDisplayName).textStyle(.secondary, Palette.text)
                IconView(.chev, size: 12).foregroundStyle(Palette.text2)
            }
            .padding(.horizontal, 10)
            .frame(height: 26)
            .ringed(radius: Radius.control, ring: Palette.line2)
            .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
    }

    private func label(for target: HandoffTarget) -> String {
        guard let status = model.status(of: target) else { return target.name }
        return status.installed ? target.name : "\(target.name) (not found)"
    }
}

private struct TypingHint: View {
    var body: some View {
        HStack(spacing: 14) {
            HStack(spacing: 6) {
                Kbd("↵")
                Text("Ask")
            }
            HStack(spacing: 6) {
                Kbd("⌘ S")
                Text("Save as a thought")
            }
            HStack(spacing: 6) {
                Kbd("esc")
                Text("Clear")
            }
        }
        .textStyle(.secondary, Palette.text3)
        .frame(height: 22)
    }
}

private struct Suggestions: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        let items = suggestions
        HStack(spacing: 6) {
            ForEach(items, id: \.title) { item in
                Button(action: item.action) {
                    Text(item.title)
                        .textStyle(.label, Palette.text2)
                        .padding(.horizontal, 8)
                        .frame(height: 22)
                        .ringed(radius: Radius.chip)
                        .contentShape(Rectangle())
                }
                .buttonStyle(PlainPressStyle())
                .hoverRow(radius: Radius.chip)
            }
        }
        .frame(height: 22)
    }

    private struct Suggestion {
        let title: String
        let action: () -> Void
    }

    /// Built from the vault: recent saves, the biggest area, and the latest area touched.
    private var suggestions: [Suggestion] {
        var out: [Suggestion] = []
        if !model.recent.isEmpty {
            out.append(
                Suggestion(title: "Pick up my latest saves") {
                    model.text = "What did I save most recently, and what should I do with it?"
                    model.ask(waitingFor: app.pendingDefaultPatch)
                })
        }
        let areas = (app.client.status?.spaceCounts ?? []).filter { $0.slug != "inbox" && $0.count > 0 }
        if let top = areas.max(by: { $0.count < $1.count }) {
            out.append(
                Suggestion(title: "What did I save about \(top.name.lowercased())?") {
                    model.text = "What did I save about \(top.name.lowercased())?"
                    model.ask(waitingFor: app.pendingDefaultPatch)
                })
        }
        if let latest = model.recent.first?.hit.space, latest != "inbox" {
            out.append(
                Suggestion(title: "Open \(app.spaceName(latest))") {
                    app.brainRoot = "space:\(latest)"
                    app.tab = .brain
                })
        }
        return out
    }
}

/// Recent saves, or live matches while typing.
private struct SavesList: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: AskModel

    var body: some View {
        let typing = !model.text.trimmingCharacters(in: .whitespaces).isEmpty
        VStack(spacing: 0) {
            HStack {
                SectionLabel(typing ? "Matches" : "Recent")
                Spacer()
                if !typing, model.totalSaves > 0 {
                    Text("\(model.recent.count) of \(model.totalSaves.formatted())").textStyle(.label, Palette.text3)
                }
            }
            .padding(.horizontal, 8)
            .padding(.bottom, 8)

            if typing {
                if model.matches.isEmpty {
                    EmptyRow(text: "Nothing yet. ↵ asks your agents, ⌘S saves it as a thought.")
                } else {
                    ForEach(model.matches) { hit in
                        SaveRow(app: app, save: RecentSave(hit: hit))
                    }
                }
            } else if model.recent.isEmpty {
                EmptyRow(
                    text: app.client.isConnected
                        ? "Nothing saved yet. Type a thought above and press ⌘S, or press ⌥Space anywhere."
                        : "Engram's background service isn't running.")
            } else {
                ForEach(model.recent) { save in
                    SaveRow(app: app, save: save)
                }
            }
        }
    }
}

private struct EmptyRow: View {
    let text: String
    var body: some View {
        Text(text)
            .textStyle(.body, Palette.text3)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 8)
            .padding(.vertical, 11)
            .hairline(.top)
    }
}

/// A ruled row: kind icon, title, area chip, status, time (.it).
struct SaveRow: View {
    @ObservedObject var app: AppModel
    let save: RecentSave

    var body: some View {
        Button {
            app.reveal(captureID: save.hit.id)
        } label: {
            HStack(spacing: 12) {
                KindIcon(kind: LibraryKind(type: save.hit.type), size: 16)
                    .frame(width: 16)
                Text(save.hit.displayTitle)
                    .textStyle(.bodyMedium)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Chip(text: app.spaceName(save.hit.space))
                SaveStatus(save: save)
                    .frame(width: 150, alignment: .leading)
                Text(When.short(save.hit.capturedAt))
                    .textStyle(.secondary, Palette.text3)
                    .monospacedDigit()
                    .frame(width: 72, alignment: .trailing)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 11)
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainPressStyle())
        .hoverRow(radius: 0)
        .hairline(.top)
    }
}

/// "Codex picked this up" in accent, "N connections", or "Not used yet".
struct SaveStatus: View {
    let save: RecentSave
    var body: some View {
        HStack(spacing: 6) {
            if let handoff = save.handoff {
                Dot(color: Palette.accent)
                Text("\(HandoffTarget.named(handoff.harness)) picked this up").textStyle(.secondary, Palette.accent)
            } else if save.hit.linkCount > 0 {
                IconView(.link, size: 13).foregroundStyle(Palette.text2)
                Text("\(save.hit.linkCount) \(save.hit.linkCount == 1 ? "connection" : "connections")").textStyle(.secondary, Palette.text2)
            } else {
                Text("Not used yet").textStyle(.secondary, Palette.text3)
            }
        }
        .lineLimit(1)
    }
}
