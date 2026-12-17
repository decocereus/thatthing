import SwiftUI

struct RemoteClient: Decodable, Identifiable, Equatable {
    static let sharedName = "default"

    let name: String
    let lastSeen: String?
    let app: String?
    var id: String { name }
    var isShared: Bool { name == Self.sharedName }
    var title: String { isShared ? "Shared token" : name }

    var detail: String {
        let seen = lastSeen.map { "Last seen \(When.short($0))" } ?? "Not used yet"
        guard let app, app != name else { return seen }
        return "\(seen) · \(app)"
    }

    enum CodingKeys: String, CodingKey {
        case name, app
        case lastSeen = "last_seen"
    }

    /// The same rule as `thing agents`, which rejects anything else.
    static func cleanName(_ raw: String) -> String? {
        let name = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().replacingOccurrences(of: " ", with: "-")
        let allowed = name.utf8.allSatisfy { c in
            (UInt8(ascii: "a")...UInt8(ascii: "z")).contains(c) || (UInt8(ascii: "0")...UInt8(ascii: "9")).contains(c)
                || [UInt8(ascii: "-"), UInt8(ascii: "_"), UInt8(ascii: ".")].contains(c)
        }
        return allowed && (1...64).contains(name.utf8.count) && name != sharedName ? name : nil
    }
}

private struct IssuedToken: Decodable, Equatable {
    let name: String
    let token: String
}

/// Lists remote MCP clients and gives each one its own token.
struct RemoteClientsView: View {
    let vault: String
    private let preview: Bool
    @State private var clients: [RemoteClient]
    @State private var adding = false
    @State private var draft = ""
    @State private var issued: IssuedToken?
    @State private var copied: String?
    @State private var replacing: RemoteClient?
    @State private var revoking: RemoteClient?
    @State private var busy = false
    @State private var error: String?

    init(vault: String, preview: [RemoteClient]? = nil) {
        self.vault = vault
        self.preview = preview != nil
        _clients = State(initialValue: preview ?? [])
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "Remote clients", detail: "Give each assistant its own token, so you can limit or revoke it alone") {
                Button("Add client…") { adding = true }.buttonStyle(.outlineSmall).disabled(adding)
            }
            if adding { addRow }
            if let issued { issuedRow(issued) }
            ForEach(clients) { client in row(client) }
            if let error {
                Text(error).textStyle(.secondary, Palette.accent).padding(.bottom, 10)
            }
        }
        .disabled(busy)
        .task(id: vault) {
            guard !preview else { return }
            while !Task.isCancelled {
                if !busy { await refresh() }
                try? await Task.sleep(for: .seconds(30))
            }
        }
        .alert("Replace the token for \(replacing?.name ?? "")?", isPresented: presented($replacing), presenting: replacing) { client in
            Button("Cancel", role: .cancel) {}
            Button("Replace token", role: .destructive) { issue("rotate", client.name) }
        } message: { _ in
            Text("The old token stops working at once.")
        }
        .alert("Revoke access for \(revoking?.name ?? "")?", isPresented: presented($revoking), presenting: revoking) { client in
            Button("Cancel", role: .cancel) {}
            Button("Revoke", role: .destructive) { revoke(client.name) }
        } message: { _ in
            Text("Its token stops working at once. Notes it saved stay in your library.")
        }
    }

    private var addRow: some View {
        HStack(spacing: 8) {
            TextField("Name, such as zuko", text: $draft)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Client name")
                .onSubmit(create)
            Button("Cancel") {
                adding = false
                draft = ""
            }
            .buttonStyle(.outlineSmall)
            Button("Create token", action: create).buttonStyle(.primarySmall).disabled(RemoteClient.cleanName(draft) == nil)
        }
        .padding(.bottom, 12)
    }

    private func issuedRow(_ issued: IssuedToken) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Copy the token for \(issued.name) now. It can’t be shown again. Set what it may do under MCP permissions.")
                .textStyle(.secondary, Palette.text2).fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                copyButton("token") { issued.token }
                copyButton("config") { try RemoteTunnel.installed().configuration(token: issued.token) }
                Spacer()
                Button("Done") { self.issued = nil }.buttonStyle(.outlineSmall)
            }
        }
        .padding(.bottom, 12)
    }

    private func row(_ client: RemoteClient) -> some View {
        HStack(spacing: 12) {
            Text(client.title).textStyle(.body)
            Spacer(minLength: 12)
            Text(client.detail).textStyle(.secondary, Palette.text3).lineLimit(1)
            if !client.isShared {
                Menu {
                    Button("Replace token…") { replacing = client }
                    Button("Revoke…", role: .destructive) { revoking = client }
                } label: {
                    Image(systemName: "ellipsis")
                }
                .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
                .accessibilityLabel("Options for \(client.name)")
            }
        }
        .padding(.vertical, 8)
    }

    private func copyButton(_ name: String, value: @escaping () throws -> String) -> some View {
        Button(copied == name ? "Copied" : "Copy \(name)") {
            do {
                Clipboard.copy(try value())
                copied = name
                error = nil
            } catch { self.error = error.localizedDescription }
        }
        .buttonStyle(.outlineSmall)
    }

    private func presented(_ item: Binding<RemoteClient?>) -> Binding<Bool> {
        Binding(get: { item.wrappedValue != nil }, set: { if !$0 { item.wrappedValue = nil } })
    }

    private func create() {
        guard let name = RemoteClient.cleanName(draft) else { return }
        guard !clients.contains(where: { $0.name == name }) else {
            error = "\(name) already has a token. Replace it from its menu."
            return
        }
        issue("create", name)
    }

    private func issue(_ verb: String, _ name: String) {
        perform {
            let data = try await AgentCommand.run(vault: vault, arguments: ["token", verb, name, "--json"])
            issued = try JSONDecoder().decode(IssuedToken.self, from: data)
            copied = nil
            adding = false
            draft = ""
        }
    }

    private func revoke(_ name: String) {
        perform {
            _ = try await AgentCommand.run(vault: vault, arguments: ["token", "revoke", name])
            if issued?.name == name { issued = nil }
        }
    }

    private func perform(_ work: @escaping @MainActor () async throws -> Void) {
        busy = true
        error = nil
        Task { @MainActor in
            defer { busy = false }
            do {
                try await work()
                await refresh()
            } catch is DaemonError {
                error = "That didn’t work. Check the files in the vault’s .thatthing folder and try again."
            } catch { self.error = error.localizedDescription }
        }
    }

    @MainActor private func refresh() async {
        guard let data = try? await AgentCommand.run(vault: vault, arguments: ["token", "list", "--json"]),
            let fresh = try? JSONDecoder().decode([RemoteClient].self, from: data)
        else { return }
        clients = fresh
    }
}
