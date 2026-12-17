import ThatThingCaptureKit
import PhotosUI
import SwiftUI

struct ContentView: View {
    @Bindable var store: CaptureStore
    @State private var text = ""
    @State private var intent = ""
    @State private var imagePNG: Data?
    @State private var photo: PhotosPickerItem?
    @State private var showingSettings = false
    @FocusState private var focus: Field?

    private enum Field { case text, intent }

    private var draft: CaptureDraft { CaptureDraft.fromComposer(text: text, intent: intent, imagePNG: imagePNG) }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    composer
                        .listRowSeparator(.hidden)
                    syncStatus
                        .listRowSeparator(.hidden, edges: .bottom)
                }
                if let error = store.queueError {
                    Text(error)
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
                if !store.pending.isEmpty {
                    Section {
                        ForEach(store.pending, id: \.id) { envelope in
                            PendingRow(envelope: envelope)
                                .swipeActions {
                                    Button("Discard", role: .destructive) { store.discard(envelope) }
                                }
                        }
                    } header: {
                        Text(store.syncEnabled ? "Waiting for your Mac" : "Saved on this iPhone")
                            .font(.footnote.weight(.medium))
                            .foregroundStyle(.secondary)
                            .textCase(nil)
                    }
                }
            }
            .listStyle(.plain)
            .scrollDismissesKeyboard(.interactively)
            .refreshable { await store.sync() }
            .navigationTitle("That Thing")
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        showingSettings = true
                    } label: {
                        Image(systemName: "laptopcomputer.and.iphone")
                    }
                    .accessibilityLabel("Mac sync settings")
                }
            }
            .sheet(isPresented: $showingSettings) {
                SyncSettingsView(store: store)
            }
            .onChange(of: photo) { _, item in loadPhoto(item) }
        }
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 14) {
            TextField("Paste a link or write a thought", text: $text, axis: .vertical)
                .font(.title3)
                .lineLimit(2...8)
                .focused($focus, equals: .text)
                .textInputAutocapitalization(.sentences)
            Divider()
            TextField("Why does it matter?", text: $intent, axis: .vertical)
                .lineLimit(1...4)
                .focused($focus, equals: .intent)
                .foregroundStyle(.secondary)
            if let imagePNG, let image = UIImage(data: imagePNG) {
                ZStack(alignment: .topTrailing) {
                    Image(uiImage: image)
                        .resizable()
                        .scaledToFit()
                        .frame(maxHeight: 180)
                        .clipShape(RoundedRectangle(cornerRadius: 6))
                    Button {
                        self.imagePNG = nil
                        photo = nil
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .symbolRenderingMode(.palette)
                            .foregroundStyle(.white, .black.opacity(0.6))
                            .font(.title3)
                    }
                    .padding(6)
                    .accessibilityLabel("Remove image")
                }
            }
            HStack(spacing: 18) {
                PhotosPicker(selection: $photo, matching: .images) {
                    Image(systemName: "photo")
                }
                .accessibilityLabel("Attach image")
                PasteButton(payloadType: String.self) { strings in
                    if let first = strings.first { text = first }
                }
                .labelStyle(.iconOnly)
                .buttonBorderShape(.capsule)
                Spacer()
                Button("Save") { save() }
                    .buttonStyle(.borderedProminent)
                    .tint(.primary)
                    .foregroundStyle(Color(uiColor: .systemBackground))
                    .disabled(draft.isEmpty)
            }
            .font(.title3)
            if let notice = store.notice {
                Text(notice)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .transition(.opacity)
            }
        }
        .padding(.vertical, 8)
    }

    private var syncStatus: some View {
        Button {
            showingSettings = true
        } label: {
            HStack(spacing: 8) {
                Circle()
                    .fill(statusColor)
                    .frame(width: 7, height: 7)
                Text(statusText)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                Spacer()
                if store.isSyncing { ProgressView().controlSize(.mini) }
            }
        }
        .buttonStyle(.plain)
    }

    private var statusColor: Color {
        if !store.syncEnabled { return .secondary.opacity(0.4) }
        return store.lastError == nil ? .green : .orange
    }

    private var statusText: String {
        guard store.syncEnabled else { return "Mac sync is off. Captures stay on this iPhone." }
        if let error = store.lastError { return error }
        return "Sending to \(store.folderName ?? "your folder")"
    }

    private func save() {
        guard store.save(draft) else { return }
        text = ""
        intent = ""
        imagePNG = nil
        photo = nil
        focus = nil
    }

    private func loadPhoto(_ item: PhotosPickerItem?) {
        guard let item else { return }
        Task {
            guard let data = try? await item.loadTransferable(type: Data.self) else { return }
            let png = await Task.detached(priority: .userInitiated) { ImageNormalizer.png(from: data) }.value
            if photo == item { imagePNG = png }
        }
    }
}

private struct PendingRow: View {
    let envelope: CaptureEnvelope

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Image(systemName: symbol)
                .foregroundStyle(.secondary)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 3) {
                Text(title)
                    .lineLimit(2)
                if !envelope.intent.isEmpty {
                    Text(envelope.intent)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
            }
            Spacer(minLength: 8)
            if let date = envelope.createdDate {
                Text(date, style: .relative)
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                    .monospacedDigit()
            }
        }
        .padding(.vertical, 4)
    }

    private var symbol: String {
        if envelope.hasImage { return "photo" }
        if envelope.sourceURL != nil { return "link" }
        return "text.alignleft"
    }

    private var title: String {
        if let source = envelope.sourceURL, envelope.content == source {
            return URL(string: source)?.host() ?? source
        }
        if envelope.content.isEmpty { return envelope.hasImage ? "Image" : "Capture" }
        return envelope.content
    }
}
