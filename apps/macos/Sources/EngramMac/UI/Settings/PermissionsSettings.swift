import Combine
import SwiftUI

/// What That Thing may see on this Mac, live from macOS, with a way to fix each one.
struct PermissionsPane: View {
    struct Snapshot: Equatable {
        var accessibility: Bool
        var screenRecording: Bool
        var automationDenial: AutomationDenial?

        static func live(_ prompts: PermissionPrompts = PermissionPrompts()) -> Snapshot {
            Snapshot(
                accessibility: AppPermission.accessibility.isGranted ?? false,
                screenRecording: AppPermission.screenRecording.isGranted ?? false,
                automationDenial: prompts.lastAutomationDenial)
        }
    }

    private let preview: Snapshot?
    @State private var status: Snapshot
    private let timer = Timer.publish(every: 1, on: .main, in: .common).autoconnect()

    init(preview: Snapshot? = nil) {
        self.preview = preview
        _status = State(initialValue: preview ?? .live())
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(AppPermission.allCases) { permission in
                SettingRow(title: permission.title, detail: detail(permission)) {
                    VStack(alignment: .trailing, spacing: 8) {
                        PermissionStatus(label: statusLabel(permission), granted: granted(permission))
                        if granted(permission) != true {
                            Button("Open System Settings") { permission.requestAndOpenSettings() }
                                .buttonStyle(.outlineSmall)
                                .help("Opens Privacy & Security > \(permission.title)")
                        }
                    }
                }
            }
            if DevSpace.isOn {
                NotWiredNote(text: "Not changed in test runs")
            }
        }
        .onReceive(timer) { _ in
            guard preview == nil else { return }
            let now = Snapshot.live()
            if now != status { withAnimation(Motion.settle) { status = now } }
        }
    }

    private func granted(_ permission: AppPermission) -> Bool? {
        switch permission {
        case .accessibility: status.accessibility
        case .screenRecording: status.screenRecording
        case .automation: status.automationDenial == nil ? nil : false
        }
    }

    private func statusLabel(_ permission: AppPermission) -> String {
        switch granted(permission) {
        case true: "Allowed"
        case false: "Not allowed"
        case nil: "Asked per browser"
        }
    }

    private func detail(_ permission: AppPermission) -> String {
        guard permission == .automation, let denial = status.automationDenial else { return permission.why }
        return "\(permission.why) Not allowed for \(denial.appName) when you last captured from it."
    }
}

private struct PermissionStatus: View {
    let label: String
    let granted: Bool?

    var body: some View {
        HStack(spacing: 6) {
            Dot(color: color, size: 6)
            Text(label).textStyle(.secondary, Palette.text2)
        }
        .accessibilityElement(children: .combine)
    }

    private var color: Color {
        switch granted {
        case true: Palette.ok
        case false: Palette.sun
        case nil: Palette.text3
        }
    }
}
