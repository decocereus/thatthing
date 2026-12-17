import AppKit
import SwiftUI

struct ProfilePane: View {
    @ObservedObject var client: DaemonClient
    @State private var profile: ProfileResponse?
    @State private var baseContent = ""
    @State private var baseUpdatedAt: String?
    @State private var draft = ""
    @State private var changedExternally = false
    @State private var saving = false
    @State private var showSnippetPreview = false
    @State private var feedback: (text: String, ok: Bool)?
    @State private var aboutMe: ProfileSource?
    @StateObject private var builder: ProfileDraftModel

    private let preview: Bool

    init(client: DaemonClient, preview: ProfileResponse? = nil, previewDraft: ProfileDraftResponse? = nil) {
        self.client = client
        self.preview = preview != nil
        let builder = ProfileDraftModel(client: client, live: preview == nil)
        if let previewDraft { builder.show(previewDraft) }
        _builder = StateObject(wrappedValue: builder)
        _profile = State(initialValue: preview)
        _baseContent = State(initialValue: preview?.content ?? "")
        _draft = State(initialValue: preview?.content ?? "")
    }

    private var isDirty: Bool {
        draft != baseContent
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            PromptRow(
                title: "Teach That Thing about me",
                detail: "For an assistant that doesn't know you yet. It interviews you, then asks before saving your profile.",
                prompt: profile?.interviewPrompt ?? ""
            ) {
                feedback = ("Copied interview prompt (\(profile?.interviewPromptVersion ?? "v1"))", true)
            }
            PromptRow(
                title: "Bring over what an assistant knows",
                detail: "For an assistant that already remembers you. It drafts notes and a profile, then asks before saving.",
                prompt: profile?.exportPrompt ?? ""
            ) {
                feedback = ("Copied export prompt (\(profile?.exportPromptVersion ?? "v1"))", true)
            }
            buildFromNotes

            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("profile.md")
                        .textStyle(.bodyMedium)
                    Spacer()
                    if let profile {
                        Text(profile.exists ? "\(profile.wordCount) words · \(profile.charCount) chars" : "Not created yet")
                            .textStyle(.secondary, Palette.text3)
                    }
                }
                if changedExternally {
                    HStack(spacing: 8) {
                        Text("profile.md changed elsewhere while you were editing.")
                            .textStyle(.secondary, Palette.accent)
                        Spacer()
                        Button("Reload latest") {
                            if let profile {
                                baseContent = profile.content
                                baseUpdatedAt = profile.updatedAt
                                draft = profile.content
                                changedExternally = false
                                feedback = ("Reloaded latest profile.md", true)
                            }
                        }
                        .buttonStyle(.outlineSmall)
                        Button("Overwrite") { save(force: true) }
                            .buttonStyle(.outlineSmall)
                            .disabled(saving)
                    }
                    .padding(10)
                    .ringed(Palette.panel, radius: 8, ring: Palette.accent.opacity(0.5))
                }
                TextEditor(text: $draft)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(Palette.text)
                    .scrollContentBackground(.hidden)
                    .padding(10)
                    .frame(minHeight: 200, maxHeight: 280)
                    .ringed(Palette.panel, radius: 10, ring: Palette.line2)

                HStack(spacing: 8) {
                    Button(saving ? "Saving…" : "Save") { save(force: false) }
                        .buttonStyle(.primarySmall)
                        .disabled(saving || !isDirty || changedExternally)
                    if draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                        let template = profile?.template, !template.isEmpty
                    {
                        Button("Use template") { draft = template }
                            .buttonStyle(.outlineSmall)
                    }
                    if isDirty {
                        Button("Revert") {
                            draft = profile?.content ?? baseContent
                            baseContent = profile?.content ?? baseContent
                            baseUpdatedAt = profile?.updatedAt
                            changedExternally = false
                        }
                        .buttonStyle(.outlineSmall)
                        .disabled(saving)
                    }
                    Spacer()
                    if let path = profile?.path, !path.isEmpty, profile?.exists == true {
                        Button("Reveal") {
                            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
                        }
                        .buttonStyle(.outlineSmall)
                    }
                }
                if let feedback {
                    Text(feedback.text)
                        .textStyle(.secondary, feedback.ok ? Palette.text2 : Palette.accent)
                }
            }
            .padding(.vertical, 14)
            .hairline(.top)

            SettingRow(
                title: "Optional harness snippet",
                detail: "Preview it and copy it into ~/.claude/CLAUDE.md or ~/.codex/AGENTS.md yourself if you want it."
            ) {
                HStack(spacing: 8) {
                    Button(showSnippetPreview ? "Hide" : "Preview") {
                        showSnippetPreview.toggle()
                    }
                    .buttonStyle(.outlineSmall)
                    Button("Copy snippet") {
                        if let snippet = profile?.harnessSnippet, !snippet.isEmpty {
                            Clipboard.copy(snippet)
                            feedback = ("Copied optional harness snippet", true)
                        }
                    }
                    .buttonStyle(.outlineSmall)
                    .disabled(profile?.harnessSnippet.isEmpty ?? true)
                }
            }

            if showSnippetPreview, let snippet = profile?.harnessSnippet {
                Text(snippet)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(Palette.text2)
                    .textSelection(.enabled)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .ringed(Palette.panel, radius: 10, ring: Palette.line2)
                    .padding(.bottom, 14)
            }
        }
        .task {
            guard !preview else { return }
            await load(initial: true)
            aboutMe = try? await client.fetchProfileSources().sources.first { $0.id == "vault-about-me" }
        }
        .onChange(of: client.revision) { _, _ in
            Task { await load(initial: false) }
        }
    }

    private func load(initial: Bool) async {
        do {
            let fetched = try await client.fetchProfile()
            profile = fetched
            if let loadError = fetched.loadError, !loadError.isEmpty {
                feedback = ("Couldn't read profile.md: \(loadError)", false)
            }
            if initial || !isDirty {
                baseContent = fetched.content
                baseUpdatedAt = fetched.updatedAt
                draft = fetched.content
                changedExternally = false
            } else if fetched.content != baseContent || fetched.updatedAt != baseUpdatedAt {
                changedExternally = true
            }
        } catch {
            feedback = ("Couldn't load profile. \(error.localizedDescription)", false)
        }
    }

    private func save(force: Bool) {
        guard !saving else { return }
        saving = true
        feedback = nil
        let toSave = draft
        let expected = baseUpdatedAt
        Task {
            defer { saving = false }
            do {
                let updated = try await client.saveProfile(
                    content: toSave,
                    expectedUpdatedAt: expected,
                    checkExpected: !force && profile?.loadError == nil
                )
                profile = updated
                baseContent = updated.content
                baseUpdatedAt = updated.updatedAt
                draft = updated.content
                changedExternally = false
                feedback = (updated.exists ? "Saved profile.md" : "Cleared profile.md", true)
            } catch let err as DaemonError where err.status == 409 {
                if let latest = try? await client.fetchProfile() {
                    profile = latest
                }
                changedExternally = true
                feedback = (err.localizedDescription, false)
            } catch {
                feedback = ("Couldn't save profile. \(error.localizedDescription)", false)
            }
        }
    }
}

extension ProfilePane {
    private var aboutMeCount: Int { aboutMe?.available == true ? aboutMe?.count ?? 0 : 0 }

    private var buildDetail: String {
        guard aboutMeCount > 0, let aboutMe else {
            return "Needs notes about you in your library. None found yet."
        }
        let source = aboutMe.detail.isEmpty ? OnboardingText.plural(aboutMe.count, "note") : aboutMe.detail
        return "Drafts a profile from \(source). You check every line before it's saved."
    }

    @ViewBuilder
    var buildFromNotes: some View {
        SettingRow(title: "Build from my notes", detail: buildDetail) {
            Button("Build") { Task { await builder.read(sources: ["vault-about-me"]) } }
                .buttonStyle(.outlineSmall)
                .disabled(aboutMeCount == 0 || builder.phase != .idle && !isFailed)
        }
        switch builder.phase {
        case .idle:
            EmptyView()
        case .reading:
            LoadingLine(text: "Reading your notes and drafting your profile…")
        case .failed(let message):
            InlineError(message).padding(.bottom, 12)
        case .ready:
            VStack(alignment: .leading, spacing: 10) {
                ProfileDraftReview(model: builder, savedTo: Format.displayPath(profile?.path ?? "profile.md"))
                HStack(spacing: 8) {
                    Button("Save") {
                        draft = builder.markdown
                        builder.cancel()
                        save(force: false)
                    }
                    .buttonStyle(.primarySmall)
                    .disabled(saving || builder.markdown.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    Button("Cancel") { builder.cancel() }
                        .buttonStyle(.outlineSmall)
                    if !builder.editingText {
                        Button("Edit as text") { builder.beginTextEdit() }
                            .buttonStyle(.outlineSmall)
                    }
                }
            }
            .padding(.bottom, 14)
        }
    }

    private var isFailed: Bool {
        if case .failed = builder.phase { return true }
        return false
    }
}

private struct PromptRow: View {
    let title: String
    let detail: String
    let prompt: String
    let onCopy: () -> Void
    @State private var showing = false

    var body: some View {
        SettingRow(title: title, detail: detail) {
            HStack(spacing: 8) {
                Button(showing ? "Hide" : "Preview") { showing.toggle() }
                    .buttonStyle(.outlineSmall)
                Button("Copy prompt") {
                    Clipboard.copy(prompt)
                    onCopy()
                }
                .buttonStyle(.primarySmall)
            }
            .disabled(prompt.isEmpty)
        }
        if showing {
            Text(prompt)
                .textStyle(.secondary, Palette.text2)
                .textSelection(.enabled)
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .ringed(Palette.panel, radius: 10, ring: Palette.line2)
                .padding(.bottom, 14)
        }
    }
}
