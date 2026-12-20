import SwiftUI

struct FocusDiagnosticsView: View {
    @ObservedObject var client: DaemonClient
    @State private var diagnostics: FocusDiagnosticsResponse?
    @State private var loading = false
    @State private var errorMessage: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            header
            commitmentStrip
            Divider().overlay(Palette.line)
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let errorMessage {
                        Text(errorMessage)
                            .font(.system(size: 12))
                            .foregroundStyle(Palette.sun)
                    }
                    turnsSection
                    interventionsSection
                    decisionsSection
                }
                .padding(.bottom, 12)
            }
        }
        .padding(18)
        .frame(minWidth: 640, minHeight: 460)
        .background(Palette.ground)
        .task { await reload() }
        .onChange(of: client.focusStatus) { _, _ in
            Task { await reload() }
        }
    }

    private var header: some View {
        HStack(alignment: .center, spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Focus Diagnostics")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(Palette.text)
                if let status = client.focusStatus {
                    let syncLabel = (status.syncEnabled ?? false) ? "on" : "off"
                    Text(
                        "Day \(status.dayKey) · Mode: \(status.mode) · Delivery: \(status.delivery) · Sync: \(syncLabel) · Decisions: \(status.decisionsProvider)"
                    )
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.text2)
                }
            }
            Spacer()
            modePicker
            Button("Refresh") { Task { await reload() } }
                .disabled(loading)
        }
    }

    private var modePicker: some View {
        HStack(spacing: 4) {
            ForEach(["shadow", "active", "paused"], id: \.self) { mode in
                let selected = client.focusStatus?.mode == mode
                Button(mode.capitalized) {
                    Task { await client.setFocusMode(mode) }
                }
                .buttonStyle(.plain)
                .font(.system(size: 11, weight: selected ? .semibold : .regular))
                .foregroundStyle(selected ? Palette.onAccent : Palette.text2)
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(selected ? Palette.accent : Palette.raised)
                .clipShape(RoundedRectangle(cornerRadius: Radius.chip))
            }
        }
    }

    @ViewBuilder
    private var commitmentStrip: some View {
        if let status = client.focusStatus, let primary = status.primaryCommitment {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(primary.label)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Palette.text)
                    Text("\(primary.shortStatus) · Nudges today: \(status.interventionsToday)/\(status.maxInterventionsPerDay)")
                        .font(.system(size: 11))
                        .foregroundStyle(primary.isCompleted ? Palette.ok : Palette.text2)
                }
                Spacer()
                Button("Done +1") {
                    Task { await client.logFocusAction("done", commitmentId: primary.id, delta: 1) }
                }
                Button("Pending") {
                    Task { await client.logFocusAction("pending", commitmentId: primary.id) }
                }
                Button("2h Pass") {
                    Task { await client.grantFocusPass(scope: "day", durationMinutes: 120, reason: "Menu bar pass") }
                }
            }
            .padding(12)
            .background(Palette.panel)
            .overlay(RoundedRectangle(cornerRadius: Radius.control).stroke(Palette.line, lineWidth: 1))
            .clipShape(RoundedRectangle(cornerRadius: Radius.control))
        }
    }

    private var turnsSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Recent Turns (Observed & Excluded)")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(Palette.text2)
            let turns = diagnostics?.recentTurns ?? []
            if turns.isEmpty {
                Text("No hook turns recorded yet. Install hooks with `thing focus hooks install`.")
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.text3)
            } else {
                ForEach(turns.prefix(20)) { turn in
                    HStack(spacing: 8) {
                        if let device = turn.deviceName, !device.isEmpty {
                            Text(device)
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(Palette.text3)
                                .frame(width: 78, alignment: .leading)
                                .lineLimit(1)
                        }
                        Text(turn.harness)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Palette.text2)
                            .frame(width: 82, alignment: .leading)
                        Text(turn.actor)
                            .font(.system(size: 10, weight: .medium, design: .monospaced))
                            .foregroundStyle(turn.actor == "human" ? Palette.ok : Palette.text3)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Palette.raised)
                            .clipShape(RoundedRectangle(cornerRadius: Radius.kbd))
                        Text(turn.canonicalRepoId ?? "-")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Palette.text)
                            .lineLimit(1)
                        Spacer()
                        Text(turn.decision)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Palette.text2)
                            .lineLimit(1)
                    }
                    .padding(.vertical, 3)
                }
            }
        }
    }

    private var interventionsSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Interventions & Shadow Triggers")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(Palette.text2)
            let items = diagnostics?.recentInterventions ?? []
            if items.isEmpty {
                Text("None recorded yet.")
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.text3)
            } else {
                ForEach(items.prefix(12)) { item in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            Text("\(item.status) · \(item.harness) · \(item.canonicalRepoId ?? "-")")
                                .font(.system(size: 11, weight: .medium, design: .monospaced))
                                .foregroundStyle(Palette.text)
                            Spacer()
                            Button("Helpful") {
                                Task { await client.sendFocusFeedback(interventionId: item.id, verdict: "helpful") }
                            }
                            .font(.system(size: 11))
                            Button("False Positive") {
                                Task { await client.sendFocusFeedback(interventionId: item.id, verdict: "false_positive") }
                            }
                            .font(.system(size: 11))
                        }
                        Text(item.reason)
                            .font(.system(size: 11))
                            .foregroundStyle(Palette.text2)
                    }
                    .padding(8)
                    .background(Palette.panel)
                    .clipShape(RoundedRectangle(cornerRadius: Radius.chip))
                }
            }
        }
    }

    private var decisionsSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Async Decision Model Evaluations")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(Palette.text2)
            let evals = diagnostics?.recentDecisionEvals ?? []
            if evals.isEmpty {
                Text("No remote Decision Model evaluations yet (configure GEMINI_API_KEY, TYPESAFE_API_KEY, or OPENAI_API_KEY).")
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.text3)
            } else {
                ForEach(evals.prefix(12)) { ev in
                    HStack(spacing: 8) {
                        Text(ev.provider)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Palette.text2)
                        Text(ev.activityIntent ?? "-")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(Palette.text)
                        Spacer()
                        Text(
                            String(
                                format: "refuge=%.2f stall=%.2f exc=%.2f score=%.1f",
                                ev.pRefuge ?? 0, ev.pStalling ?? 0, ev.pException ?? 0, ev.nudgeScore ?? 0)
                        )
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(ev.wouldNudge ? Palette.sun : Palette.text3)
                    }
                    .padding(.vertical, 2)
                }
            }
        }
    }

    private func reload() async {
        loading = true
        defer { loading = false }
        await client.fetchFocusStatus()
        do {
            diagnostics = try await client.fetchFocusDiagnostics(limit: 40)
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
