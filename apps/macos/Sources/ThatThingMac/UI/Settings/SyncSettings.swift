import AppKit
import SwiftUI

struct SyncPane: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @State private var syncing = false
    @State private var settingUp = false
    @State private var editingRemote = false
    @State private var remoteURL = ""
    @State private var remoteToken = ""
    @State private var remoteDeviceName = Host.current().localizedName ?? ""
    @State private var connectingRemote = false
    @State private var needsUnlock = false
    @State private var unlockPassphrase = ""
    @State private var server = ""
    @State private var passphrase = ""
    @State private var error: String?
    @State private var tokenInKeychain = false

    private var sync: SyncStatusSummary { client.status?.sync ?? .localOnly }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            vaultHostSection
            if !client.isRemote {
                MobileInboxSettings(inbox: app.mobileInbox)
                SettingRow(title: "This Mac", detail: client.status?.deviceName) {
                    RowValue(thisMacState)
                }
                if sync.enabled {
                    SettingRow(title: "Relay") { RowValue(sync.serverURL ?? "") }
                    SettingRow(title: "Encryption") { RowValue(tokenInKeychain ? "End-to-end · Keychain" : "End-to-end") }
                    if !sync.conflicts.isEmpty {
                        SettingRow(title: "Conflicts", detail: "Both copies are kept in the vault") {
                            RowValue("\(sync.conflicts.count)")
                        }
                    }
                    if needsUnlock {
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Enter your vault passphrase to unlock sync for this session")
                                .textStyle(.secondary, Palette.text2)
                            HStack(spacing: 8) {
                                SecureField("Passphrase", text: $unlockPassphrase)
                                    .textFieldStyle(.plain)
                                    .textStyle(.body)
                                    .padding(.horizontal, 10).frame(height: 30)
                                    .ringed(Palette.panel, radius: 8, ring: Palette.line2)
                                    .onSubmit {
                                        if !unlockPassphrase.isEmpty && !syncing { syncNow(passphrase: unlockPassphrase) }
                                    }
                                Button(syncing ? "Unlocking…" : "Unlock & sync") { syncNow(passphrase: unlockPassphrase) }
                                    .buttonStyle(.primary)
                                    .disabled(unlockPassphrase.isEmpty || syncing)
                                Button("Cancel") {
                                    needsUnlock = false
                                    unlockPassphrase = ""
                                    error = nil
                                }
                                .buttonStyle(.outline)
                            }
                        }
                        .padding(.top, 14)
                        .hairline(.top)
                    } else {
                        HStack(spacing: 8) {
                            Button(syncing ? "Syncing…" : "Sync now") { syncNow(passphrase: nil) }
                                .buttonStyle(.outline).disabled(syncing)
                        }
                        .padding(.top, 14)
                        .hairline(.top)
                    }
                } else if settingUp {
                    setupForm
                } else {
                    SettingRow(title: "That Thing sync", detail: "Off. This Mac does not sync your vault.") {
                        Button("Set up") { settingUp = true }.buttonStyle(.outlineSmall)
                    }
                }
            }
            if let error {
                Text(error).textStyle(.secondary, Palette.accent).padding(.top, 10)
            }
        }
        .task(id: sync.enabled) {
            guard !client.isRemote else { return }
            tokenInKeychain = (try? await client.fetchSettings())?.sync.tokenInKeychain ?? false
        }
    }

    @ViewBuilder
    private var vaultHostSection: some View {
        if client.isRemote {
            SettingRow(
                title: "Vault host",
                detail: "Connected to \(client.remoteHostLabel ?? client.baseURL.absoluteString) (no local vault files copied)"
            ) {
                Button("Disconnect") { disconnectRemote() }.buttonStyle(.outlineSmall)
            }
        } else if editingRemote {
            VStack(alignment: .leading, spacing: 10) {
                Text("Remote vault URL").textStyle(.secondary, Palette.text2)
                TextField("https://mcp.thatthing.app", text: $remoteURL)
                    .textFieldStyle(.plain)
                    .textStyle(.body)
                    .padding(.horizontal, 10).frame(height: 30)
                    .ringed(Palette.panel, radius: 8, ring: Palette.line2)
                Text("Client bearer token").textStyle(.secondary, Palette.text2)
                SecureField("eng_mcp_…", text: $remoteToken)
                    .textFieldStyle(.plain)
                    .textStyle(.body)
                    .padding(.horizontal, 10).frame(height: 30)
                    .ringed(Palette.panel, radius: 8, ring: Palette.line2)
                Text("Device label").textStyle(.secondary, Palette.text2)
                TextField("This Mac's name", text: $remoteDeviceName)
                    .textFieldStyle(.plain)
                    .textStyle(.body)
                    .padding(.horizontal, 10).frame(height: 30)
                    .ringed(Palette.panel, radius: 8, ring: Palette.line2)
                HStack {
                    Button("Cancel") { editingRemote = false }.buttonStyle(.outline)
                    Button(connectingRemote ? "Connecting…" : "Connect") { connectRemote() }
                        .buttonStyle(.primary)
                        .disabled(remoteURL.isEmpty || remoteToken.isEmpty || connectingRemote)
                }
                .padding(.top, 4)
            }
            .padding(.bottom, 14)
            .hairline(.bottom)
        } else {
            SettingRow(
                title: "Vault host",
                detail: "This Mac stores the vault locally. Or connect to an always-on host."
            ) {
                Button("Connect remote") { editingRemote = true }.buttonStyle(.outlineSmall)
            }
        }
    }

    private func connectRemote() {
        let trimmedURL = remoteURL.trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let trimmedTok = remoteToken.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: trimmedURL),
            let scheme = url.scheme?.lowercased(),
            scheme == "http" || scheme == "https"
        else {
            error = "Enter a valid http:// or https:// URL."
            return
        }
        connectingRemote = true
        error = nil
        Task {
            defer { connectingRemote = false }
            do {
                var req = URLRequest(url: url.appendingPathComponent("api/v1/health"))
                req.setValue("Bearer \(trimmedTok)", forHTTPHeaderField: "Authorization")
                req.timeoutInterval = 8
                let (_, response) = try await URLSession.shared.data(for: req)
                guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
                    error = "Remote host rejected the token or is unreachable."
                    return
                }
                let conn = RemoteVaultConnection(
                    url: url,
                    token: trimmedTok,
                    deviceName: remoteDeviceName.trimmingCharacters(in: .whitespacesAndNewlines)
                )
                try RemoteVaultConnection.save(conn)
                remoteToken = ""
                editingRemote = false
                await client.applyRemoteConnection(conn)
                app.show("Connected to \(conn.hostLabel)", dot: Palette.ok)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func disconnectRemote() {
        error = nil
        Task {
            do {
                try RemoteVaultConnection.clear()
                await client.applyRemoteConnection(nil)
                app.show("Switched back to local vault", dot: Palette.ok)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private var thisMacState: String {
        guard sync.enabled else { return "On this Mac only" }
        if sync.pendingChanges > 0 { return "\(sync.pendingChanges) changes waiting" }
        if let at = sync.lastSyncAt, let date = Format.date(at) {
            return "Synced \(When.short(date))"
        }
        return "Up to date"
    }

    private var setupForm: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Relay address").textStyle(.secondary, Palette.text2)
            TextField("https://", text: $server)
                .textFieldStyle(.plain)
                .textStyle(.body)
                .padding(.horizontal, 10).frame(height: 30)
                .ringed(Palette.panel, radius: 8, ring: Palette.line2)
            Text("Passphrase").textStyle(.secondary, Palette.text2)
            SecureField("Used to make the key on this Mac. It's never sent.", text: $passphrase)
                .textFieldStyle(.plain)
                .textStyle(.body)
                .padding(.horizontal, 10).frame(height: 30)
                .ringed(Palette.panel, radius: 8, ring: Palette.line2)
            HStack {
                Button("Cancel") { settingUp = false }.buttonStyle(.outline)
                Button("Turn on sync") { register() }
                    .buttonStyle(.primary)
                    .disabled(server.isEmpty || passphrase.count < 8)
            }
            .padding(.top, 4)
        }
        .padding(.top, 14)
        .hairline(.top)
    }

    private func register() {
        error = nil
        Task {
            do {
                let result = try await client.registerSync(serverURL: server, passphrase: passphrase, vaultID: sync.vaultID)
                passphrase = ""
                settingUp = false
                app.show(result.warning ?? "Sync is on", dot: Palette.ok)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func syncNow(passphrase: String?) {
        syncing = true
        error = nil
        Task {
            defer { syncing = false }
            do {
                let report = try await client.triggerSync(passphrase: passphrase)
                unlockPassphrase = ""
                needsUnlock = false
                app.show("Synced. \(report.pulled) in, \(report.pushed) out", dot: Palette.ok)
            } catch let err as DaemonError where err.status == 401 {
                needsUnlock = true
                self.error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}
