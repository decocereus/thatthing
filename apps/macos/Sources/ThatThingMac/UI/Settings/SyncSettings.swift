import AppKit
import SwiftUI

struct SyncPane: View {
    @ObservedObject var app: AppModel
    @ObservedObject var client: DaemonClient
    @State private var syncing = false
    @State private var settingUp = false
    @State private var needsUnlock = false
    @State private var unlockPassphrase = ""
    @State private var server = ""
    @State private var passphrase = ""
    @State private var error: String?
    @State private var tokenInKeychain = false

    private var sync: SyncStatusSummary { client.status?.sync ?? .localOnly }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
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
            if let error {
                Text(error).textStyle(.secondary, Palette.accent).padding(.top, 10)
            }
        }
        .task(id: sync.enabled) {
            tokenInKeychain = (try? await client.fetchSettings())?.sync.tokenInKeychain ?? false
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
