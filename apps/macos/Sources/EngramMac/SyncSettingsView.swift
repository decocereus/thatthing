import AppKit
import SwiftUI

/// Where the vault lives, which device this is, and end-to-end encrypted sync.
struct SyncSettingsView: View {
    @ObservedObject var client: DaemonClient
    @ObservedObject var router: AppRouter

    @State private var passphrase = ""
    @State private var isSyncing = false
    @State private var result: HUDToast?

    private var status: DaemonStatus? { client.status }
    private var sync: SyncStatusSummary { status?.sync ?? .localOnly }

    var body: some View {
        VStack(spacing: 0) {
            TitlebarStrip(horizontalPadding: 14) {
                SidebarRevealControls(router: router)
                Text("Sync & Vault")
                    .font(.system(size: 14, weight: .semibold))
                    .allowsHitTesting(false)
                Spacer(minLength: 8)
            }
            Theme.hairline.frame(height: 1)
            ScrollView {
                content
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.streamBackground)
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Your captures are plain Markdown files in a folder you own. Sync encrypts them on this Mac before anything is uploaded.")
                .font(.system(size: 13))
                .lineSpacing(2)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 560, alignment: .leading)
                .padding(.bottom, 4)

            card("Vault", symbol: "folder") {
                row("Location") {
                    HStack(spacing: 8) {
                        Text(displayPath(status?.vaultDir))
                            .font(.system(size: 12, design: .monospaced))
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                        Button("Reveal in Finder") {
                            if let dir = status?.vaultDir, !dir.isEmpty {
                                NSWorkspace.shared.open(URL(fileURLWithPath: dir))
                            }
                        }
                        .buttonStyle(SoftButtonStyle())
                        .disabled(status?.vaultDir.isEmpty != false)
                    }
                }
                row("Captures") { value("\((status?.captureCount ?? 0).formatted())") }
                row("Device") { value(status?.deviceName.isEmpty == false ? status?.deviceName ?? "" : "Unknown") }
                row("Daemon") {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(client.isConnected ? Theme.success : Theme.danger)
                            .frame(width: 7, height: 7)
                        value(client.isConnected ? "Running, version \(status?.version ?? "unknown")" : "Offline")
                    }
                }
            }

            card("End-to-end encrypted sync", symbol: "lock.icloud") {
                row("Status") {
                    HStack(spacing: 6) {
                        Image(systemName: sync.enabled ? "checkmark.icloud" : "icloud.slash")
                            .font(.system(size: 11))
                            .foregroundStyle(sync.enabled ? AnyShapeStyle(Theme.success) : AnyShapeStyle(.secondary))
                        value(sync.enabled ? "Connected" : "Local only")
                    }
                }
                if let server = sync.serverURL {
                    row("Server") { value(server) }
                }
                row("Last synced") {
                    value(sync.lastSyncAt.map { "\(Format.fullDate($0)), revision \(sync.lastSyncedRev)" } ?? "Never")
                }
                row("Pending changes") {
                    value("\(sync.pendingChanges)")
                        .foregroundStyle(sync.pendingChanges > 0 ? AnyShapeStyle(Theme.amber) : AnyShapeStyle(.primary))
                }
                if !sync.conflicts.isEmpty {
                    row("Conflicts") {
                        VStack(alignment: .leading, spacing: 3) {
                            ForEach(sync.conflicts, id: \.self) { conflict in
                                Text(conflict)
                                    .font(.system(size: 11.5, design: .monospaced))
                                    .foregroundStyle(Theme.danger)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                        }
                    }
                }

                Theme.hairline.frame(height: 1).padding(.vertical, 2)

                HStack(spacing: 8) {
                    SecureField("Vault passphrase", text: $passphrase)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13))
                        .padding(.horizontal, 10)
                        .frame(height: 30)
                        .frame(maxWidth: 300)
                        .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .overlay {
                            RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(Theme.hairline, lineWidth: 1)
                        }
                        .onSubmit(runSync)
                    Button(action: runSync) {
                        HStack(spacing: 6) {
                            if isSyncing {
                                ProgressView().controlSize(.small).scaleEffect(0.7).frame(width: 12, height: 12)
                            } else {
                                Image(systemName: "arrow.triangle.2.circlepath").font(.system(size: 10, weight: .bold))
                            }
                            Text(isSyncing ? "Syncing" : "Sync Now")
                        }
                    }
                    .buttonStyle(PrimaryButtonStyle())
                    .disabled(isSyncing || !client.isConnected)
                    Spacer()
                }
                if let result {
                    Label(result.message, systemImage: result.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(result.isError ? Theme.danger : Theme.success)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text("The passphrase never leaves this Mac. It derives the key that encrypts every file before upload.")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.tertiary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(.horizontal, 28)
        .padding(.top, 22)
        .padding(.bottom, 36)
        .frame(maxWidth: 760, alignment: .leading)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func card<Content: View>(
        _ title: String, symbol: String, @ViewBuilder content: () -> Content
    ) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 7) {
                Image(systemName: symbol)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                Text(title)
                    .font(.system(size: 13.5, weight: .semibold))
            }
            .padding(.bottom, 2)
            content()
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.cardFill, in: RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.card, style: .continuous).strokeBorder(Theme.hairline, lineWidth: 1)
        }
    }

    private func row<Content: View>(_ label: String, @ViewBuilder content: () -> Content) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(label)
                .font(.system(size: 12.5))
                .foregroundStyle(.secondary)
                .frame(width: 120, alignment: .leading)
            content()
            Spacer(minLength: 0)
        }
    }

    private func value(_ text: String) -> Text {
        Text(text).font(.system(size: 12.5))
    }

    private func displayPath(_ path: String?) -> String {
        guard let path, !path.isEmpty else { return "Unknown" }
        return path.replacingOccurrences(of: NSHomeDirectory(), with: "~")
    }

    private func runSync() {
        guard !isSyncing else { return }
        isSyncing = true
        result = nil
        Task {
            do {
                let report = try await client.triggerSync(passphrase: passphrase.isEmpty ? nil : passphrase)
                var message = "Synced to revision \(report.latestRev): \(report.pulled) pulled, \(report.pushed) pushed."
                if !report.conflicts.isEmpty {
                    message += " \(report.conflicts.count) \(report.conflicts.count == 1 ? "conflict needs" : "conflicts need") review."
                }
                result = HUDToast(message: message, isError: false)
            } catch {
                result = HUDToast(message: "Sync failed: \(error.localizedDescription)", isError: true)
            }
            isSyncing = false
        }
    }
}
