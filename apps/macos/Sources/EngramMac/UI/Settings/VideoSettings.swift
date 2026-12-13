import AppKit
import SwiftUI

struct VideoTranscriptionSettingsView: View {
    @ObservedObject var client: DaemonClient
    @State private var settings: SettingsResponse?
    @State private var confirmingDownload: Bool
    @State private var saving = false
    @State private var error: String?

    private static let providers = ["auto", "cohere-mlx", "whisper-cli"]

    init(
        client: DaemonClient,
        initialSettings: SettingsResponse? = nil,
        initialConfirmingDownload: Bool = false
    ) {
        self.client = client
        _settings = State(initialValue: initialSettings)
        _confirmingDownload = State(initialValue: initialConfirmingDownload)
    }

    private var config: VideoTranscriptionSettings {
        settings?.videoTranscription ?? VideoTranscriptionSettings()
    }

    private var status: VideoTranscriptionStatus {
        settings?.videoTranscriptionStatus ?? VideoTranscriptionStatus()
    }

    private var isDownloading: Bool {
        status.download.status == "downloading"
    }

    private var readyEngines: [String] {
        var out: [String] = []
        for model in status.detectedModels where model.runtimeReady && !out.contains(model.engine) {
            out.append(model.engine)
        }
        return out
    }

    private var toggleBinding: Binding<Bool> {
        Binding(
            get: { config.enabled || confirmingDownload || isDownloading },
            set: { wantOn in
                handleToggle(wantOn)
            }
        )
    }

    private var detail: String {
        if isDownloading {
            return status.download.stage ?? "Downloading Cohere Transcribe 2…"
        }
        if let active = status.activeReadyModel {
            let suffix = "\(active.name) (\(active.formattedSize) in \(active.source))"
            return config.enabled
                ? "On-device · Reusing \(suffix)"
                : "On-device · Ready to reuse \(suffix)"
        }
        if status.cohereModelPresent && !status.cohereRuntimeReady {
            return "Cohere Transcribe 2 found on disk · needs MLX speech runtime to enable"
        }
        if config.enabled {
            return "Enabled · download a local speech model below to transcribe uncaptioned videos"
        }
        return "On-device speech-to-text for Reels, X clips, local videos, and noisy talks"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(title: "Video transcription", detail: detail) {
                if saving {
                    ProgressView().controlSize(.small)
                } else {
                    Toggle("", isOn: toggleBinding)
                        .toggleStyle(QuietToggleStyle())
                        .accessibilityLabel(Text("Local video transcription"))
                }
            }

            if isDownloading {
                downloadingCard
            } else if confirmingDownload {
                confirmDownloadCard
            }

            if config.enabled && readyEngines.count > 1 {
                SettingRow(
                    title: "Speech engine",
                    detail: status.activeReadyModel.map { "Using \($0.name)" } ?? "Automatic"
                ) {
                    engineMenu
                }
            } else if config.enabled && status.appleSilicon && !status.cohereModelPresent && !isDownloading && !confirmingDownload {
                SettingRow(
                    title: "Cohere Transcribe 2",
                    detail: "Faster and cleaner on technical terms than Whisper (~\(formattedDownloadGB) GB)"
                ) {
                    Button("Download…") {
                        error = nil
                        confirmingDownload = true
                    }
                    .buttonStyle(.outlineSmall)
                }
            }

            if let errText = error ?? (status.download.status == "failed" ? status.download.error : nil) {
                Text(errText)
                    .textStyle(.secondary, Palette.accent)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.bottom, 10)
            }
        }
        .task {
            if settings == nil {
                await refresh()
            }
        }
        .task(id: isDownloading) {
            guard isDownloading else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(1200))
                await refresh()
                if status.download.status != "downloading" {
                    break
                }
            }
        }
    }

    private var formattedDownloadGB: String {
        String(format: "%.1f", status.cohereDownloadSizeGB)
    }

    private var confirmTitle: String {
        if status.cohereModelPresent && !status.cohereRuntimeReady {
            return "Install MLX speech runtime?"
        }
        return "Download Cohere Transcribe 2 (~\(formattedDownloadGB) GB)?"
    }

    private var confirmDescription: String {
        if status.cohereModelPresent && !status.cohereRuntimeReady {
            return "Cohere Transcribe 2 is already cached on this Mac. Install mlx-audio to run it locally with zero extra model downloads."
        }
        return
            "Runs locally on Apple Silicon (Apache 2.0) and is stored in the shared HuggingFace cache so other apps can reuse it. Nothing leaves this Mac."
    }

    private var missingDownloadPrereq: String? {
        if !status.appleSilicon {
            return
                "Cohere Transcribe 2 MLX requires an Apple Silicon Mac. You can still place a ggml Whisper model on disk with whisper-cli."
        }
        if !status.cohereRuntimeReady && status.missingTools.contains("uv") {
            return "Install uv first (brew install uv) so That Thing can set up the MLX runtime."
        }
        return nil
    }

    private var confirmDownloadCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(confirmTitle).textStyle(.bodyMedium)
            Text(confirmDescription)
                .textStyle(.secondary, Palette.text2)
                .fixedSize(horizontal: false, vertical: true)
            if let prereq = missingDownloadPrereq {
                Text(prereq)
                    .textStyle(.secondary, Palette.accent)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 8) {
                Button(status.cohereModelPresent ? "Install runtime & enable" : "Download & enable") {
                    startDownload()
                }
                .buttonStyle(.primarySmall)
                .disabled(saving || missingDownloadPrereq != nil)

                Button("Not now") {
                    confirmingDownload = false
                    error = nil
                }
                .buttonStyle(.outlineSmall)
                .disabled(saving)
            }
            .padding(.top, 2)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .ringed(Palette.panel, radius: 10, ring: Palette.line2)
        .padding(.bottom, 12)
    }

    private var downloadingCard: some View {
        HStack(spacing: 10) {
            ProgressView().controlSize(.small)
            VStack(alignment: .leading, spacing: 2) {
                Text(status.download.stage ?? "Downloading Cohere Transcribe 2…")
                    .textStyle(.bodyMedium)
                Text("Saved in ~/.cache/huggingface/hub so other tools can reuse it.")
                    .textStyle(.small, Palette.text3)
            }
            Spacer(minLength: 8)
            Button("Cancel") { cancelDownload() }
                .buttonStyle(.outlineSmall)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .ringed(Palette.panel, radius: 10, ring: Palette.line2)
        .padding(.bottom, 12)
    }

    private var engineMenu: some View {
        Menu {
            ForEach(Self.providers, id: \.self) { provider in
                Button(Self.engineName(provider)) { chooseProvider(provider) }
            }
        } label: {
            HStack(spacing: 6) {
                Text(Self.engineName(config.provider))
                IconView(.chev, size: 10).foregroundStyle(Palette.text3)
            }
            .textStyle(.body)
            .padding(.horizontal, 10)
            .frame(height: 26)
            .ringed(radius: Radius.control)
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .fixedSize()
    }

    static func engineName(_ provider: String) -> String {
        switch provider {
        case "auto": "Automatic"
        case "cohere-mlx": "Cohere Transcribe 2"
        case "whisper-cli": "Whisper CLI"
        default: Format.titleCase(slug: provider)
        }
    }

    private func handleToggle(_ wantOn: Bool) {
        error = nil
        if !wantOn {
            confirmingDownload = false
            if isDownloading {
                cancelDownload()
            }
            if config.enabled {
                patch(VideoTranscriptionPatch(enabled: false))
            }
            return
        }
        if status.ready {
            confirmingDownload = false
            patch(VideoTranscriptionPatch(enabled: true))
        } else {
            confirmingDownload = true
        }
    }

    private func chooseProvider(_ provider: String) {
        guard provider != config.provider else { return }
        patch(VideoTranscriptionPatch(provider: provider))
    }

    private func refresh() async {
        if let fresh = try? await client.fetchSettings() {
            settings = fresh
            if fresh.videoTranscription.enabled {
                confirmingDownload = false
            }
        }
    }

    private func patch(_ body: VideoTranscriptionPatch) {
        saving = true
        Task {
            defer { saving = false }
            do {
                settings = try await client.patchVideoTranscription(body)
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func startDownload() {
        saving = true
        error = nil
        Task {
            defer { saving = false }
            do {
                settings = try await client.downloadVideoTranscriptionModel()
                confirmingDownload = false
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func cancelDownload() {
        Task {
            do {
                settings = try await client.cancelVideoTranscriptionDownload()
                confirmingDownload = false
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}
