import SwiftUI
import UniformTypeIdentifiers

struct SyncSettingsView: View {
    @Bindable var store: CaptureStore
    @Environment(\.dismiss) private var dismiss
    @State private var choosingFolder = false

    private var enabled: Binding<Bool> {
        Binding(
            get: { store.syncEnabled },
            set: { on in
                if on { choosingFolder = true } else { store.disableSync() }
            }
        )
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Toggle("Send captures to a folder", isOn: enabled)
                } footer: {
                    Text(
                        "Off by default. Until you turn this on, captures never leave this iPhone."
                    )
                }

                if store.syncEnabled {
                    Section("Folder") {
                        LabeledContent("Sending to", value: store.folderName ?? "Unknown")
                        if let lastSync = store.lastSync {
                            LabeledContent("Last delivered") {
                                Text(lastSync, style: .relative)
                            }
                        }
                        if let error = store.lastError {
                            Text(error)
                                .font(.footnote)
                                .foregroundStyle(.orange)
                        }
                        Button("Send now") { Task { await store.sync() } }
                            .disabled(store.isSyncing)
                        Button("Choose a different folder") { choosingFolder = true }
                    }
                }

                Section("How it works") {
                    Text(
                        "Each capture is written as one small file into the folder you choose. Pick a folder your Mac can also see, such as a folder in iCloud Drive, then select it in That Thing on your Mac under Settings → Sync and devices → iPhone imports."
                    )
                    Text(
                        "Captures wait on this iPhone while you're offline or the folder is unavailable, and are sent the next time That Thing opens or refreshes in the background."
                    )
                }

                Section("Privacy") {
                    Text(
                        "These files are not end-to-end encrypted by That Thing. They hold your text, links, notes and images as plain JSON, protected only by the storage that holds the folder, such as your iCloud account. Any person, device or app with access to that folder can read them."
                    )
                    Text(
                        "That Thing's encrypted sync does not cover this route. Turn it off at any time; files already in the folder stay there."
                    )
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
            .navigationTitle("Send to your Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .fileImporter(isPresented: $choosingFolder, allowedContentTypes: [.folder]) { result in
                if case .success(let url) = result { store.enableSync(folder: url) }
            }
        }
    }
}
