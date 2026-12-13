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
    @State private var showInterviewPreview = false
    @State private var showSnippetPreview = false
    @State private var feedback: (text: String, ok: Bool)?

    private var isDirty: Bool {
        draft != baseContent
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingRow(
                title: "Teach That Thing about me",
                detail: "Paste this interview prompt into any connected agent to build your profile with confirmation."
            ) {
                HStack(spacing: 8) {
                    Button(showInterviewPreview ? "Hide" : "Preview") {
                        showInterviewPreview.toggle()
                    }
                    .buttonStyle(.outlineSmall)
                    Button("Copy prompt") {
                        if let prompt = profile?.interviewPrompt, !prompt.isEmpty {
                            Clipboard.copy(prompt)
                            feedback = ("Copied interview prompt (\(profile?.interviewPromptVersion ?? "v1"))", true)
                        }
                    }
                    .buttonStyle(.primarySmall)
                    .disabled(profile?.interviewPrompt.isEmpty ?? true)
                }
            }

            if showInterviewPreview, let prompt = profile?.interviewPrompt {
                Text(prompt)
                    .textStyle(.secondary, Palette.text2)
                    .textSelection(.enabled)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .ringed(Palette.panel, radius: 10, ring: Palette.line2)
                    .padding(.bottom, 14)
            }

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
                detail: "That Thing never edits ~/.claude/CLAUDE.md or ~/.codex/AGENTS.md. Preview and copy only if you want it."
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
        .task { await load(initial: true) }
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
