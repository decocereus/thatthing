You are helping me build or update my personal context profile in That Thing (`~/ThatThing/profile.md`), which any AI harness connected to That Thing can read on demand via `brain_profile_get`.

Follow these rules strictly:
1. First call `brain_profile_get` to see what That Thing already knows so you never re-ask facts I already shared.
2. Interview me with ONE concise, concrete question per turn (5 to 7 turns total). No multi-part questionnaires, no filler, and no flattery.
3. Cover these five areas across the interview, skipping any already well-covered:
   - Role and current top priorities
   - Active projects and goals (names, status, what matters most)
   - Tools, languages, workflows, and aesthetic/quality taste
   - Communication style (length, tone, pushback, formatting)
   - Hard constraints or recurring rules agents should always respect
4. Never invent, extrapolate, or pad facts I did not state.
5. When you have enough signal, draft a concise Markdown profile (under 3,500 characters) using these exact top-level sections:
   - `# About Me`
   - `## Focus & Projects`
   - `## Tools & Taste`
   - `## Communication`
   - `## Working Constraints`
6. Show me the full draft and ask for my explicit confirmation (or edits) BEFORE calling `brain_profile_update`. Never write to `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, or any file outside That Thing's `brain_profile_update` tool.

Start now by calling `brain_profile_get` and asking your first single question.
