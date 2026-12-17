import SwiftUI

struct RecallView: View {
    @ObservedObject var app: AppModel
    @ObservedObject var model: RecallModel
    @ObservedObject var agent: AskModel
    let close: () -> Void
    let focus: () -> Void
    var resized: (CGFloat) -> Void = { _ in }
    enum Mode { case results, save, ask }
    @State var mode: Mode = .results
    @State private var expanded = false
    @State private var detail: SearchHit?
    @State private var editing = false
    @State private var copied = false
    @FocusState private var inputFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 7) {
                if mode == .results && detail == nil {
                    ThatThingMark(size: 20)
                } else {
                    Button {
                        detail = nil
                        mode = .results
                    } label: {
                        Image(systemName: "chevron.left")
                    }
                    .buttonStyle(PlainPressStyle()).accessibilityLabel("Back to results")
                }
                Text(mode == .ask ? "Ask about this" : mode == .save ? "Save to That Thing" : "Recall").textStyle(.bodyMedium)
                Text("·").foregroundStyle(Palette.text3)
                Text(model.sourceLabel).textStyle(.secondary, Palette.text2).lineLimit(1)
                Spacer()
                Button(action: close) { Image(systemName: "xmark").frame(width: 22, height: 22) }
                    .foregroundStyle(Palette.text2).buttonStyle(PlainPressStyle()).hoverRow(radius: 6)
                    .accessibilityLabel("Close recall").help("Close (Esc)")
            }.padding(.bottom, 12)

            if let detail {
                preview(detail)
            } else {
                context
                switch mode {
                case .results: results
                case .save: save
                case .ask: ask
                }
            }
        }
        .padding(16)
        .frame(width: 472)
        .fixedSize(horizontal: false, vertical: true)
        .background(Palette.panel, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Palette.line2))
        .onGeometryChange(for: CGFloat.self) {
            $0.size.height
        } action: { height in
            resized(height.rounded(.up))
        }
        .frame(maxHeight: .infinity, alignment: .top)
    }

    @ViewBuilder private var context: some View {
        if model.resolving {
            Text("Reading selection…").textStyle(.body, Palette.text2)
        } else if mode == .results && (editing || !model.hasSelection) {
            VStack(alignment: .leading, spacing: 7) {
                if !editing {
                    Text("No selection detected. Paste the passage to search it.").textStyle(.secondary, Palette.text2)
                }
                TextField("Paste or type text", text: $model.selection, axis: .vertical)
                    .textFieldStyle(.plain).textStyle(.body).lineLimit(1...4)
                    .padding(10).ringed(Palette.raised, radius: 9, ring: Palette.line2)
                    .focused($inputFocused)
                    .onTapGesture { beginEditing() }
                    .onChange(of: model.selection) {
                        copied = false
                        model.saved = false
                        editing = true
                        model.refreshMatches()
                    }
            }
        } else if model.hasSelection {
            HStack(alignment: .top, spacing: 10) {
                RoundedRectangle(cornerRadius: 2).fill(Palette.sun).frame(width: 3)
                if expanded && mode == .results {
                    ScrollView {
                        Text(model.selection).textStyle(.body).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(height: 112)
                } else {
                    Text(model.selection).textStyle(.body).lineLimit(mode == .results ? 3 : 2)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                if mode == .results && model.selection.count > 110 {
                    Button {
                        expanded.toggle()
                    } label: {
                        Image(systemName: expanded ? "chevron.up" : "chevron.down").frame(width: 20, height: 20)
                    }.buttonStyle(PlainPressStyle()).foregroundStyle(Palette.text2)
                        .accessibilityLabel(expanded ? "Collapse selection" : "Read full selection")
                }
            }.padding(11).background(Palette.raised.opacity(0.65), in: RoundedRectangle(cornerRadius: 10))
        } else if let title = model.context.title {
            Text(title).textStyle(.body).lineLimit(2)
        }
    }

    private var results: some View {
        VStack(alignment: .leading, spacing: 9) {
            if let hit = model.savedPage {
                HStack(spacing: 5) {
                    Image(systemName: "checkmark.circle.fill").foregroundStyle(Palette.ok)
                    Text("Already saved in \(app.spaceName(hit.space))").textStyle(.secondary, Palette.text2)
                    Spacer()
                    Text(When.short(hit.capturedAt)).textStyle(.secondary, Palette.text3)
                }
                resultRow(hit)
            } else if model.loading {
                Text("Checking this page…").textStyle(.secondary, Palette.text2)
            } else if let title = model.context.title, model.url != nil {
                Text(title).textStyle(.secondary, Palette.text2).lineLimit(1)
            }
            if !model.related.isEmpty {
                Text("Related saves").textStyle(.label, Palette.text3)
                ForEach(model.related) { hit in resultRow(hit) }
            } else if model.hasSelection && !model.loading && !model.searching && model.savedPage == nil && model.lookupError == nil {
                Text("No matching saves yet.").textStyle(.secondary, Palette.text2)
            }
            if let error = model.lookupError { Text(error).textStyle(.secondary, Palette.text2) }
            Divider()
            HStack(spacing: 9) {
                if model.hasSelection {
                    Button {
                        Clipboard.copy(model.selection)
                        copied = true
                    } label: {
                        Image(systemName: copied ? "checkmark" : "doc.on.doc").frame(width: 26, height: 26)
                    }.buttonStyle(PlainPressStyle()).hoverRow(radius: 6).help("Copy selection").accessibilityLabel("Copy selection")
                }
                Spacer()
                if model.saved {
                    Label("Saved", systemImage: "checkmark").textStyle(.secondary, Palette.ok)
                } else if model.hasSelection || (model.savedPage == nil && model.url != nil) {
                    Button(model.hasSelection ? "Save highlight" : "Save page") {
                        mode = .save
                        beginEditing()
                    }
                    .buttonStyle(.outlineSmall).disabled(!model.canSave)
                }
                Button("Ask agent") {
                    mode = .ask
                    beginEditing()
                }
                .buttonStyle(.primary).disabled(!model.canAsk || model.loading)
            }
        }.padding(.top, 13)
    }

    private func resultRow(_ hit: SearchHit) -> some View {
        Button {
            detail = hit
        } label: {
            HStack(spacing: 9) {
                KindIcon(kind: LibraryKind(type: hit.type), size: 15)
                VStack(alignment: .leading, spacing: 3) {
                    Text(hit.displayTitle).textStyle(.bodyMedium).lineLimit(1)
                    if !hit.intent.isEmpty { Text(hit.intent).textStyle(.secondary, Palette.text2).lineLimit(1) }
                }.frame(maxWidth: .infinity, alignment: .leading)
                Image(systemName: "chevron.right").foregroundStyle(Palette.text3)
            }.padding(.vertical, 4).contentShape(Rectangle())
        }.buttonStyle(PlainPressStyle()).hoverRow(radius: 6).help("Preview this save")
    }

    private func preview(_ hit: SearchHit) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(hit.displayTitle).textStyle(.heading).lineLimit(3)
            ScrollView {
                Text([hit.intent, hit.snippet].filter { !$0.isEmpty }.joined(separator: "\n\n"))
                    .textStyle(.body).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }.frame(height: 126)
            HStack {
                PassageLink(hit: hit)
                Spacer()
                Button("Open in That Thing") {
                    close()
                    app.reveal(hit)
                    app.showLibraryWindow()
                }.buttonStyle(.outlineSmall)
            }
        }
    }

    private var save: some View {
        VStack(alignment: .leading, spacing: 10) {
            TextField("Why do you want to remember this? (optional)", text: $model.intent)
                .textFieldStyle(.plain).textStyle(.body).focused($inputFocused)
                .onSubmit { submitSave() }
            if let error = model.saveError { Text(error).textStyle(.secondary, Palette.accent).lineLimit(3) }
            HStack {
                Text(model.hasSelection ? "Saves a separate highlight" : "Saves this page").textStyle(.secondary, Palette.text2)
                Spacer()
                Button(model.saving ? "Saving…" : "Save") { submitSave() }.buttonStyle(.primary).disabled(!model.canSave)
            }
        }.padding(.top, 16)
    }

    private var ask: some View {
        VStack(alignment: .leading, spacing: 11) {
            if !agent.question.isEmpty {
                Text(agent.question).textStyle(.bodyMedium).lineLimit(2)
                if !agent.answer.isEmpty {
                    ScrollView {
                        AnswerMarkdown(text: agent.answer).frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                    }.frame(height: 166)
                } else if agent.answering {
                    Text("Thinking…").textStyle(.secondary, Palette.text2)
                }
            }
            if let message = agent.answerError ?? agent.recallNotice {
                Text(message).textStyle(.secondary, Palette.accent).lineLimit(3)
            }
            TextField(agent.answer.isEmpty ? "Ask a question…" : "Ask a follow-up…", text: $agent.text)
                .textFieldStyle(.plain).textStyle(.body).focused($inputFocused)
                .padding(10).ringed(Palette.raised, radius: 9, ring: Palette.line2).onSubmit { submitQuestion() }
            HStack {
                HandoffMenu(app: app, model: agent)
                Spacer()
                if agent.answering {
                    Button("Stop") { agent.stopAnswer() }.buttonStyle(.outlineSmall)
                } else {
                    Button("Send") { submitQuestion() }.buttonStyle(.primary)
                        .disabled(PageExtractor.nonEmpty(agent.text) == nil)
                }
            }
            Text(scope).textStyle(.small, Palette.text2).lineLimit(2)
        }.padding(.top, 14)
    }

    private var scope: String {
        let what =
            model.hasSelection
            ? (model.savedPage == nil ? "the selection" : "the selection and saved page excerpt") : "the saved page excerpt"
        return "Sends \(what) and recent turns to your agent."
    }

    private func submitQuestion() {
        guard !agent.answering else { return }
        guard let version = app.client.status?.version,
            version.compare("2.0.1", options: .numeric) != .orderedAscending
        else {
            agent.recallNotice = "Restart That Thing before asking about a selection."
            return
        }
        agent.recallNotice = nil
        agent.ask(waitingFor: app.pendingDefaultPatch, selection: PageExtractor.nonEmpty(model.selection), sourceID: model.savedPage?.id)
    }

    private func submitSave() {
        Task {
            await model.save()
            if model.saved { mode = .results }
        }
    }

    private func beginEditing() {
        focus()
        DispatchQueue.main.async { inputFocused = true }
    }
}
