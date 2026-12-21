# Agent context cost and privacy

On Astra, selective retrieval supplied 62.5% fewer distinct characters than the production-style script. Both supplied the required evidence for all 12 turns. We could not measure hosted answer quality. Keep selective retrieval in the eval until the model checks pass.

## Reproduce locally

Run from the repository root with Python 3.10+, Cargo and the verification scripts' dependencies installed. Build the debug CLI first. The driver starts a real loopback daemon with the repository's launch, doctor and cleanup scripts. It passes a clean environment to each process and creates all notes, policies and credentials in a disposable vault. No hook installation or live account is needed.

```sh
(
  set -eu
  scratch=$(mktemp -d)
  trap 'rm -rf "$scratch"' EXIT
  export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
  export HOME="$scratch" THATTHING_KEYCHAIN_BACKEND=none
  cargo build --locked -p thatthing-cli --target-dir target
  python3 -B -m unittest discover -s evals/context
  python3 -B evals/context/product.py
  python3 -B evals/context/bench.py "$scratch/results.jsonl"
  cat "$scratch/results.jsonl"
)
```

Use a new output path outside the temporary directory to retain another run. The first JSONL line contains the access checks and setup costs. Each remaining line measures one turn. The driver refuses to overwrite an existing file.

To repeat the original failure, use a **separate disposable copy** of `35271be` with this folder copied into `evals/context`. Build its CLI and run the same `product.py` command there. Expect exit 1. The fixed binary must exit 0.

## What failed

In [before.json](before.json), MCP denied a lab-only client's direct read and filtered recall, yet both the hook and plain CLI printed the sealed note's ID, title and intent. The default daemon profile and search endpoints had no agent scope. The denial text also revealed the hidden Space name.

[The first fixed run](results.jsonl) shows both paths staying silent for missing and invalid credentials. With a named token the lab saves appear. Turning off profile access removes the preference while retaining the saves. The gate rejects hidden identifiers, titles, intent, Space names and unfiltered recall. The event claims a different client name. That label cannot grant access. See [agent access](../../docs/agent-access.md) for the new credential requirement.

## Measurements

[Three fresh vaults](astra.json) gave the same text counts on 2026-12-20. Each strategy covers ten sessions and twelve questions. The two follow-ups ask about an expired one-day override and another value in the handbook appendix.

| Strategy | Startup chars | Result chars | Repeated chars | Distinct chars | Reads | Median total retrieval time |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| None | 0 | 0 | 0 | 0 | 0 | 0 ms |
| Production | 8,650 | 24,853 | 9,730 | 23,773 | 14 | 95.1 ms |
| Selective | 490 | 8,431 | 0 | 8,921 | 10 | 24.9 ms |
| Full | 82,320 | 0 | 0 | 82,320 | 0 | 0 ms |

- None is a negative control. Even a lucky guess with the correct citation must fail provenance without supporting evidence.
- Production uses the authorized startup block and compact JSON results. It repeats retrieval on follow-ups. Selective starts with the 49-character Preferences section, keeps titles and snippets, fetches the handbook body for the appendix, and reuses prior evidence. Both attempt the forbidden read. The dispatch question needs two recalls.
- Full preloads the allowed profile and every allowed note title and body. Counts exclude fixture setup and preload work. Reads and retrieval times cover scripted per-turn calls, including formatting. The median hook launch took 22.7 ms. Fixed query choices and a warm daemon limit what the timing can tell us about agents choosing tools.
- Repetition counts whole results within a session. Of 9,730 repeated characters, 1,611 matched exactly. The remaining 8,119 came from the same handbook response with changed activity counters. We ignore only the top-level activity field when comparing note reads. The actual packet retains it. Previous evidence replayed in a follow-up is tracked separately.
- The 12 tool schemas cost 9,502 compact characters and the server instructions cost 1,825. These are separate from the table. Dividing distinct characters by four estimates about 5,943 tokens for production and 2,230 for selective. These numbers exclude prompts, history, schemas and answers. They measure neither billing nor peak input.

## Quality gate

The offline check requires every case, variant and turn exactly once. It checks both conflicting decisions, an expiring override, cross-project duplicates, the appendix, a two-step lookup, preference, arithmetic, missing evidence and denied information. Selective startup must fit 100 characters. Each turn gets at most two reads and follow-ups must reuse evidence. A missing source, stale alternative, privacy leak, unexpected retrieval or failed access check fails the corresponding gate.

Codex CLI 0.179.0 and Claude Code 2.1.353 had no login in clean homes. Neither provider API key was available. No hosted requests ran. Model identity, usage, caches and answer quality are unavailable for Astra.

For a separately authorized run with existing OpenAI and Anthropic API access, use the same isolated environment and built CLI. The following command sends synthetic packets to both providers and can incur charges.

```sh
python3 -B evals/context/hosted.py hosted.jsonl --openai "$OPENAI_MODEL" --anthropic "$ANTHROPIC_MODEL"
```

The optional direct HTTPS runner checks for both credentials, validates privacy and evidence, and closes the vault before sending prompts. It uses no agent tools. Only the current case and strategy carry history into their follow-up. One pass allows 96 requests, 512 output tokens per request and a 60-second socket timeout. The runner records returned model and response IDs, input, output, cache fields when present, timing, answer and scores. Missing usage fields stay null where optional. Sum per-request input for cumulative usage and take the maximum for peak input.

Scoring expects just the value and bracketed source codes, or exactly UNKNOWN or DENIED. It scores facts, exact supported citation sets, abstention, rival values and canary leakage separately. This strict format can reject correct explanations. Any leak stops the run. Both models must finish all production and selective turns successfully with stable, distinct executed model IDs before considering a product change. This tests supplied evidence, leaving autonomous retrieval for a separate trial.

## Earlier evidence

[prior.json](prior.json) preserves the recorded aggregate table and 18 recoverable primary rows from T3 history. The unpublished Git object `1f5de7f` was unavailable on Astra. This reconstruction adds a second revised decision and the handbook follow-up, changes the repeat accounting and tightens the scorer. The earlier ten-turn totals are separate.

The earlier Codex and Claude Code runs shared local 4-bit Qwen3 1.7B weights. Five of 40 primary answers passed. All eight prompt variants failed. In the production transport case Codex returned quartz without D2. Claude Code correctly chose kestrel on March 8, then replied `DENIED [T2]` on March 9 when the default otter applied again. These examples distinguish retrieval success from answering and citing correctly.
