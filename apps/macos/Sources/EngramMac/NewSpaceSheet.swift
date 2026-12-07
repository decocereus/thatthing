import SwiftUI

/// Creates a space. The description matters: Engram uses it to decide which captures belong there.
struct NewSpaceSheet: View {
    @ObservedObject var client: DaemonClient
    /// Called with the new space's slug after it is created.
    let onCreate: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var description = ""
    @State private var isCreating = false
    @State private var error: String?
    @FocusState private var nameFocused: Bool

    private var trimmedName: String {
        name.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var slug: String {
        AgentCatalog.slug(fromName: trimmedName)
    }

    private var isDuplicate: Bool {
        client.status?.spaceCounts.contains { $0.slug == slug } == true
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 12) {
                Image(systemName: Theme.spaceSymbol(slug))
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(Theme.spaceColor(slug))
                    .frame(width: 40, height: 40)
                    .background(Theme.spaceColor(slug).opacity(0.14), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .animation(.easeOut(duration: 0.15), value: slug)
                VStack(alignment: .leading, spacing: 2) {
                    Text("New Space")
                        .font(.system(size: 16, weight: .semibold))
                    Text("A space groups captures around one topic or project.")
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
            }

            VStack(alignment: .leading, spacing: 6) {
                fieldLabel("Name")
                TextField("Design Inspiration", text: $name)
                    .textFieldStyle(.plain)
                    .font(.system(size: 14))
                    .padding(.horizontal, 10)
                    .frame(height: 32)
                    .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .focused($nameFocused)
                    .onSubmit(create)
                if isDuplicate {
                    Text("A space named “\(trimmedName)” already exists.")
                        .font(.system(size: 11.5))
                        .foregroundStyle(Theme.danger)
                }
            }

            VStack(alignment: .leading, spacing: 6) {
                fieldLabel("What belongs here")
                TextField(
                    "Landing pages, type pairings, and motion references for client work",
                    text: $description, axis: .vertical
                )
                .textFieldStyle(.plain)
                .font(.system(size: 13))
                .lineLimit(3...5)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Theme.subtleFill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                Text("Engram reads this to file new captures automatically.")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.tertiary)
            }

            if let error {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.danger)
                    .fixedSize(horizontal: false, vertical: true)
            }

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                    .buttonStyle(SoftButtonStyle())
                    .keyboardShortcut(.cancelAction)
                Button(action: create) {
                    HStack(spacing: 6) {
                        if isCreating {
                            ProgressView().controlSize(.small).scaleEffect(0.7).frame(width: 12, height: 12)
                        }
                        Text("Create Space")
                    }
                }
                .buttonStyle(PrimaryButtonStyle())
                .keyboardShortcut(.defaultAction)
                .disabled(trimmedName.isEmpty || isDuplicate || isCreating)
            }
        }
        .padding(22)
        .frame(width: 440)
        .tint(Theme.accent)
        .onAppear { nameFocused = true }
    }

    private func fieldLabel(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 12, weight: .medium))
            .foregroundStyle(.secondary)
    }

    private func create() {
        guard !trimmedName.isEmpty, !isDuplicate, !isCreating else { return }
        isCreating = true
        error = nil
        let known = Set(client.status?.spaceCounts.map(\.slug) ?? [])
        Task {
            do {
                try await client.createSpace(
                    name: trimmedName,
                    description: description.trimmingCharacters(in: .whitespacesAndNewlines)
                )
                // Use the slug the daemon assigned, in case it differs from the local guess.
                let created = client.status?.spaceCounts.map(\.slug).first { !known.contains($0) } ?? slug
                onCreate(created)
                dismiss()
            } catch {
                self.error = error.localizedDescription
                isCreating = false
            }
        }
    }
}
