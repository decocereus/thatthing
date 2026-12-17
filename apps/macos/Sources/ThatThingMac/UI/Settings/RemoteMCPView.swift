import SwiftUI

struct RemoteMCPView: View {
    @State private var state: RemoteTunnel.State
    @State private var configuring = false
    @State private var rotating = false
    @State private var busy = false
    @State private var error: String?
    @State private var copied: String?
    private let preview: Bool
    private let vault: String?
    private let previewClients: [RemoteClient]?

    init(vault: String?, preview: RemoteTunnel.State? = nil, previewClients: [RemoteClient]? = nil) {
        self.vault = vault
        self.preview = preview != nil
        self.previewClients = previewClients
        _state = State(initialValue: preview ?? .init())
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "Remote MCP", detail: detail) {
                if state.configured {
                    Toggle("Enable remote MCP", isOn: Binding(get: { state.enabled }, set: toggle))
                        .labelsHidden().toggleStyle(QuietToggleStyle())
                } else {
                    Button("Set up…") { configuring = true }.buttonStyle(.outlineSmall)
                }
            }
            if state.configured {
                if state.enabled {
                    Text(state.endpoint).textStyle(.body).textSelection(.enabled)
                    HStack(spacing: 8) {
                        copyButton("URL") { _ in state.endpoint }
                        copyButton("token") { try $0.token() }
                        copyButton("config") { try $0.configuration() }
                        Spacer()
                        Button("Rotate token…") { rotating = true }.buttonStyle(.outlineSmall)
                    }
                    .padding(.vertical, 12)
                } else {
                    Button("Change tunnel…") { configuring = true }.buttonStyle(.outlineSmall).padding(.bottom, 12)
                }
            }
            if let error {
                Text(error).textStyle(.secondary, Palette.accent).padding(.bottom, 10)
            }
            if state.configured, let vault {
                RemoteClientsView(vault: vault, preview: previewClients)
            }
        }
        .disabled(busy)
        .task {
            guard !preview, let tunnel = try? RemoteTunnel.installed() else { return }
            while !Task.isCancelled {
                let update = await tunnel.status()
                if !busy { state = update }
                try? await Task.sleep(for: .seconds(4))
            }
        }
        .sheet(isPresented: $configuring) {
            TunnelSetup(host: state.hostname) { updated in
                state = updated
                error = nil
            }
        }
        .alert("Replace the MCP token?", isPresented: $rotating) {
            Button("Cancel", role: .cancel) {}
            Button("Rotate token", role: .destructive) { perform { try $0.rotate() } }
        } message: {
            Text("Every client that uses the shared token will need the new one. Clients with their own token keep working.")
        }
    }

    private var detail: String {
        if !state.configured { return "Connect a remote agent through a Cloudflare Tunnel." }
        if !state.enabled { return "Off · \(state.hostname)" }
        return state.connected ? "Tunnel connected · Streamable HTTP" : "Waiting for Cloudflare · Check your tunnel and network"
    }

    private func toggle(_ on: Bool) {
        perform { tunnel in
            if on { try tunnel.enable() } else { try tunnel.disable() }
        }
    }

    private func perform(_ operation: @escaping @Sendable (RemoteTunnel) throws -> Void) {
        busy = true
        error = nil
        copied = nil
        Task {
            defer { busy = false }
            do {
                let tunnel = try RemoteTunnel.installed()
                try await Task.detached { try operation(tunnel) }.value
                state = await tunnel.status()
            } catch { self.error = error.localizedDescription }
        }
    }

    private func copyButton(_ name: String, value: @escaping (RemoteTunnel) throws -> String) -> some View {
        Button(copied == name ? "Copied" : "Copy \(name)") {
            do {
                Clipboard.copy(try value(RemoteTunnel.installed()))
                copied = name
                error = nil
                Task {
                    try? await Task.sleep(for: .seconds(2))
                    if copied == name { copied = nil }
                }
            } catch { self.error = error.localizedDescription }
        }
        .buttonStyle(.outlineSmall)
    }
}

private struct TunnelSetup: View {
    @Environment(\.dismiss) private var dismiss
    @State var host: String
    @State private var token = ""
    @State private var error: String?
    @State private var busy = false
    let completion: (RemoteTunnel.State) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Set up remote MCP").textStyle(.title)
            Text("Create a dedicated Cloudflare Tunnel. Route only ^/mcp$ on your hostname to http://127.0.0.1:53648.")
                .textStyle(.body, Palette.text2).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            TextField("mcp.thatthing.app", text: $host).accessibilityLabel("Public hostname")
            SecureField("Cloudflare tunnel token", text: $token)
            Text(
                "That Thing starts the tunnel at login. Anyone with the shared MCP token gets the default agent permissions. Saving replaces any previous token."
            )
            .textStyle(.secondary, Palette.text2).fixedSize(horizontal: false, vertical: true)
            if let error { Text(error).textStyle(.secondary, Palette.accent) }
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.buttonStyle(.outlineSmall)
                Button("Enable remote MCP", action: save).buttonStyle(.primarySmall).disabled(host.isEmpty || token.isEmpty)
            }
        }
        .padding(24).frame(width: 440).disabled(busy).interactiveDismissDisabled(busy)
    }

    private func save() {
        busy = true
        let hostname = host
        let credential = token
        Task {
            defer { busy = false }
            do {
                let tunnel = try RemoteTunnel.installed()
                try await Task.detached {
                    try tunnel.configure(hostname: hostname, token: credential)
                    try tunnel.enable()
                }.value
                token = ""
                completion(await tunnel.status())
                dismiss()
            } catch { self.error = error.localizedDescription }
        }
    }
}
