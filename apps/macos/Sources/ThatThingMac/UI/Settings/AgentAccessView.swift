import AppKit
import SwiftUI

struct AgentRule: Decodable, Equatable {
    var read = true
    var write = false
    var delete = false
    var video = true
    var profile = "read"
    var spaces = ["*"]

    func arguments(for name: String) -> [String] {
        let base = [
            "set", name, "--read", read ? "on" : "off", "--write", write ? "on" : "off",
            "--delete", delete ? "on" : "off", "--video", video ? "on" : "off", "--profile-access", profile,
        ]
        return base + (spaces.contains("*") ? ["--all-spaces"] : ["--spaces", spaces.joined(separator: ",")])
    }
}

private struct AgentSnapshot: Decodable {
    struct Policy: Decodable {
        let fallback: AgentRule
        let profiles: [String: AgentRule]
        enum CodingKeys: String, CodingKey {
            case fallback = "default"
            case profiles
        }
    }
    let policy: Policy?
    let remoteClients: [RemoteClient]?
    enum CodingKeys: String, CodingKey {
        case policy
        case remoteClients = "remote_clients"
    }
}

private struct AgentRead: Decodable {
    let ts: String
    let tool: String
    let allowed: Bool
    let captures: [String]?
}

enum AgentCommand {
    static func run(vault: String, arguments: [String]) async throws -> Data {
        guard vault.hasPrefix("/"), let binary = await DaemonClient.locateThingBinary() else {
            throw CocoaError(.fileNoSuchFile)
        }
        return try await Task.detached(priority: .userInitiated) {
            let task = Process()
            task.executableURL = binary
            task.arguments = ["--vault", vault, "agents"] + arguments
            let pipe = Pipe()
            task.standardOutput = pipe
            task.standardError = FileHandle.nullDevice
            try task.run()
            let timeout = DispatchWorkItem { if task.isRunning { task.terminate() } }
            DispatchQueue.global().asyncAfter(deadline: .now() + 8, execute: timeout)
            defer { timeout.cancel() }
            let data = try pipe.fileHandleForReading.readToEnd() ?? Data()
            task.waitUntilExit()
            guard task.terminationStatus == 0 else {
                throw DaemonError(
                    status: 0, message: "Could not load or save permissions. Check agent-policy.toml in the vault’s .thatthing folder.")
            }
            return data
        }.value
    }
}

struct AgentAccessView: View {
    let status: DaemonStatus
    let profiles: [String]
    @Environment(\.dismiss) private var dismiss
    @State private var snapshot: AgentSnapshot?
    @State private var profile = "default"
    @State private var rule = AgentRule()
    @State private var reads: [AgentRead] = []
    @State private var error: String?
    @State private var busy = false
    @State private var saved = false

    init(status: DaemonStatus, profiles: [String], preview: Bool = false) {
        self.status = status
        self.profiles = profiles
        if preview { _snapshot = State(initialValue: AgentSnapshot(policy: nil, remoteClients: nil)) }
        self.preview = preview
    }

    private let preview: Bool

    private var names: [String] {
        let existing = snapshot?.policy?.profiles.keys.map { $0 } ?? []
        let remote = snapshot?.remoteClients?.map(\.name) ?? []
        return ["default"] + Set(profiles + existing + remote).subtracting(["default"]).sorted()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("MCP permissions").textStyle(.title)
            Picker("Connection", selection: $profile) {
                ForEach(names, id: \.self) { name in
                    Text(name == "default" ? "Default (including the shared remote token)" : name).tag(name)
                }
            }
            Text("Reconnect older clients to use named profiles. These rules apply to That Thing MCP calls only.")
                .textStyle(.secondary, Palette.text2).fixedSize(horizontal: false, vertical: true)
            if let snapshot {
                if snapshot.policy == nil {
                    Text("All agents currently have full access. Saving enables read-only defaults for other connections.")
                        .textStyle(.secondary, Palette.accent).fixedSize(horizontal: false, vertical: true)
                }
                HStack(spacing: 16) {
                    Toggle("Read", isOn: $rule.read)
                    Toggle("Write", isOn: $rule.write)
                    Toggle("Delete", isOn: $rule.delete)
                    Toggle("Video", isOn: $rule.video)
                }
                Picker("Personal profile", selection: $rule.profile) {
                    Text("No access").tag("none")
                    Text("Read").tag("read")
                    Text("Edit").tag("write")
                }.pickerStyle(.segmented)
                spaceMenu
                Divider()
                Text("Recent reads").textStyle(.heading)
                recent
            }
            if let error { Text(error).textStyle(.secondary, Palette.accent) }
            HStack {
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                if saved { Text("Saved").textStyle(.secondary, Palette.text2) }
                Button("Save permissions") { Task { await load(save: true) } }
                    .buttonStyle(.primary)
                    .disabled(snapshot == nil || rule.spaces.isEmpty)
            }
        }
        .disabled(busy)
        .padding(24)
        .frame(width: 500)
        .background(Palette.ground)
        .onChange(of: rule) { saved = false }
        .task(id: profile) { if !preview { await load(save: false) } }
    }

    private var spaceMenu: some View {
        HStack {
            Menu("Spaces") {
                Button("All spaces") { rule.spaces = ["*"] }
                ForEach(status.spaceCounts) { space in
                    Toggle(
                        space.name,
                        isOn: Binding(
                            get: { rule.spaces.contains("*") || rule.spaces.contains(space.slug) },
                            set: { enabled in
                                if rule.spaces.contains("*") { rule.spaces = status.spaceCounts.map(\.slug) }
                                rule.spaces.removeAll { $0 == space.slug }
                                if enabled { rule.spaces.append(space.slug) }
                            }))
                }
            }.fixedSize()
            Text(rule.spaces.contains("*") ? "All spaces" : rule.spaces.joined(separator: ", "))
                .textStyle(.secondary, Palette.text2).lineLimit(2)
        }
    }

    private var recent: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 7) {
                if reads.isEmpty { Text("No reads recorded for this profile.").textStyle(.secondary, Palette.text2) }
                ForEach(reads.indices, id: \.self) { i in
                    let entry = reads[i]
                    HStack {
                        Text(entry.tool).textStyle(.secondary)
                        Spacer()
                        Text(entry.allowed ? "\(entry.captures?.count ?? 0) saves" : "Denied").textStyle(.secondary, Palette.text2)
                        Text(When.short(entry.ts)).textStyle(.secondary, Palette.text3)
                    }
                    .help(entry.captures?.joined(separator: ", ") ?? entry.tool)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }.frame(height: 90)
    }

    @MainActor private func load(save: Bool) async {
        busy = true
        error = nil
        saved = false
        reads = []
        defer { busy = false }
        do {
            if save {
                _ = try await AgentCommand.run(vault: status.vaultDir, arguments: rule.arguments(for: profile))
            }
            let data = try await AgentCommand.run(vault: status.vaultDir, arguments: ["list", "--json"])
            let fresh = try JSONDecoder().decode(AgentSnapshot.self, from: data)
            snapshot = fresh
            rule = fresh.policy?.profiles[profile] ?? fresh.policy?.fallback ?? AgentRule()
            let log = try await AgentCommand.run(vault: status.vaultDir, arguments: ["reads", "--profile", profile, "--json"])
            reads = try JSONDecoder().decode([AgentRead].self, from: log)
            saved = save
        } catch {
            snapshot = nil
            self.error = error.localizedDescription
        }
    }
}
