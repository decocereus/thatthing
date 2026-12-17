import SwiftUI

/// Small things a save still needs from the user: a reason, or a second try at reading its page.
enum CaptureFollowUp {
    static func needsWhy(_ hit: SearchHit) -> Bool {
        !hit.hasIntent && !hit.superseded
    }

    /// A link whose page was never read, or whose read failed. "pending" is still in progress.
    static func notProcessed(_ capture: any CaptureDescribing) -> Bool {
        guard capture.webURL != nil else { return false }
        guard let status = capture.enrichmentStatus else { return true }
        return status == "failed"
    }
}

/// "Add why" under a library row. Opens a one-line field; Enter saves the reason, Esc cancels.
struct AddWhyField: View {
    let client: DaemonClient
    let captureID: String
    @State private var editing: Bool
    @State private var draft: String
    @State private var saving = false
    @State private var error: String?
    @FocusState private var focused: Bool

    init(client: DaemonClient, captureID: String, editing: Bool = false, draft: String = "") {
        self.client = client
        self.captureID = captureID
        _editing = State(initialValue: editing)
        _draft = State(initialValue: draft)
    }

    var body: some View {
        if editing {
            VStack(alignment: .leading, spacing: 4) {
                TextField("Why you saved it", text: $draft)
                    .textFieldStyle(.plain)
                    .textStyle(.secondary)
                    .focused($focused)
                    .disabled(saving)
                    .padding(.horizontal, 8)
                    .frame(height: 26)
                    .ringed(Palette.panel, radius: 7, ring: focused ? Palette.accent : Palette.line2)
                    .onSubmit(save)
                    .onKeyPress(.escape) {
                        cancel()
                        return .handled
                    }
                    .onAppear { DispatchQueue.main.async { focused = true } }
                    .accessibilityLabel("Why you saved it")
                Text(error ?? (saving ? "Saving" : "Enter to save · Esc to cancel"))
                    .textStyle(.small, error == nil ? Palette.text3 : Palette.sun)
                    .fontWeight(.regular)
            }
        } else {
            Button {
                error = nil
                editing = true
            } label: {
                HStack(spacing: 4) {
                    IconView(.plus, size: 11)
                    Text("Add why")
                }
                .textStyle(.small, Palette.accent)
                .padding(.vertical, 2)
                .contentShape(Rectangle())
            }
            .buttonStyle(PlainPressStyle())
            .help("Add a note about why you saved this")
        }
    }

    private func cancel() {
        editing = false
        draft = ""
        error = nil
    }

    private func save() {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else {
            cancel()
            return
        }
        saving = true
        error = nil
        Task {
            do {
                _ = try await client.updateCapture(id: captureID, patch: CapturePatch(intent: text))
                saving = false
                editing = false
            } catch {
                saving = false
                self.error = "Couldn't save. Try again."
            }
        }
    }
}

/// "Not processed · Retry" in the detail view, for a link whose page was never read.
struct NotProcessedLine: View {
    let client: DaemonClient
    let captureID: String
    let refreshed: (CaptureItemResponse) -> Void
    @State private var running = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Dot(color: running ? Palette.accent : Palette.text3, size: 5)
                if running {
                    Text("Reading the page").textStyle(.secondary, Palette.text2)
                    ProgressView().controlSize(.mini)
                } else {
                    Text("Not processed").textStyle(.secondary, Palette.text3)
                    Text("·").textStyle(.secondary, Palette.text3)
                    Button("Retry", action: retry)
                        .buttonStyle(PlainPressStyle())
                        .textStyle(.secondary, Palette.accent)
                        .help("Read the page again for a summary and search")
                }
            }
            if let error {
                Text(error).textStyle(.small, Palette.sun).fontWeight(.regular)
            }
        }
    }

    private func retry() {
        running = true
        error = nil
        Task {
            do {
                let item = try await client.enrichCapture(id: captureID)
                running = false
                refreshed(item)
                if CaptureFollowUp.notProcessed(item.frontmatter) {
                    error = "Couldn't read the page. Try again later."
                }
            } catch {
                running = false
                self.error = "Couldn't read the page. \(error.localizedDescription)"
            }
        }
    }
}
