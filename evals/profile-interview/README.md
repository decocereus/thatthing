# Profile Interview Eval Harness (`evals/profile-interview/`)

Deterministic + live multi-model evaluation harness for That Thing's versioned `"Teach That Thing about me"` interview prompt ([prompt_v1.md](./prompt_v1.md)).

`crates/core/src/profile.rs` asserts in `cargo test` that `PROFILE_INTERVIEW_PROMPT_V1` stays byte-identical to `prompt_v1.md`.

## Files
- `prompt_v1.md` — Canonical v1 interview prompt.
- `personas.json` — 4 diverse user personas with ground-truth facts, expected keywords, and hallucination traps.
- `rubric.json` — Weighted rubric covering: reading `brain_profile_get` first, one question per turn, confirmation before `brain_profile_update`, never modifying global `~/.claude/CLAUDE.md` or `~/.codex/AGENTS.md`, required Markdown sections, conciseness (`<= 3,500` chars), fact coverage, and zero hallucinations/sycophancy.
- `fixtures/sample_runs.json` — Deterministic pass/fail baseline transcripts used to validate the scorer in CI.
- `eval.py` — Stdlib-only Python 3 runner.

## Usage

```bash
# 1. Deterministic CI check (zero network, zero API keys)
python3 evals/profile-interview/eval.py --mode fixture

# 2. Score recorded multi-model transcripts
python3 evals/profile-interview/eval.py --mode score --input path/to/runs.json

# 3. Self-simulation smoke test against local Claude or Codex CLIs (MCP + tools disabled;
#    cannot touch ~/ThatThing; scores draft-quality checks only)
python3 evals/profile-interview/eval.py --mode live --harness claude --persona indie-founder-video
python3 evals/profile-interview/eval.py --mode live --harness codex --persona indie-founder-video
```
