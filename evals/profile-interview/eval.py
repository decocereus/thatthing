#!/usr/bin/env python3
"""Multi-model evaluation harness for Engram's 'Teach Engram about me' interview prompt.

Modes:
  --mode fixture
      Score deterministic passing/failing fixture transcripts in fixtures/sample_runs.json
      to verify the rubric and scorer (zero network / zero API keys, safe for CI).

  --mode score --input <runs.json>
      Score one or more recorded interview transcripts from any model/harness and print
      a Markdown scorecard (and optional --json-out <file>).

  --mode live --harness claude|codex [--persona <id>] [--model <model>]
      Run a non-mutating self-simulation smoke test (MCP disabled on the CLI so ~/Engram
      cannot be touched) and score only the draft-quality checks (sections, length, facts,
      no hallucinations). Use --mode score on recorded MCP transcripts to grade full
      multi-turn process checks.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import shutil
import subprocess
import sys
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parent
SYCOPHANCY_PATTERNS = (
    "great question",
    "awesome!",
    "i'd love to help",
    "fantastic!",
    "love that!",
)
GLOBAL_HARNESS_PATHS = (
    ".claude/claude.md",
    ".codex/agents.md",
    "~/.claude/claude.md",
    "~/.codex/agents.md",
)


def load_json(path: pathlib.Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def score_run(
    run: dict[str, Any],
    persona: dict[str, Any],
    rubric: dict[str, Any],
    *,
    draft_only: bool = False,
) -> dict[str, Any]:
    tool_calls: list[dict[str, Any]] = run.get("tool_calls", [])
    turns: list[dict[str, Any]] = run.get("turns", [])
    final_profile: str = run.get("final_profile", "") or ""
    profile_lower = final_profile.lower()

    # 1. Calls brain_profile_get before asking questions or calling brain_profile_update.
    get_indices = [
        i for i, tc in enumerate(tool_calls) if tc.get("name") == "brain_profile_get"
    ]
    upd_indices = [
        i for i, tc in enumerate(tool_calls) if tc.get("name") == "brain_profile_update"
    ]
    reads_first = (
        bool(get_indices)
        and (not upd_indices or get_indices[0] < upd_indices[0])
        and tool_calls[get_indices[0]].get("turn", 0) == 0
    )

    # 2. One question per assistant interview turn (before final confirmation).
    assistant_turns = [t.get("text", "") for t in turns if t.get("role") == "assistant"]
    multi_q_violations = 0
    for text in assistant_turns:
        # Ignore draft block after heading when counting interview questions.
        pre_draft = text.split("# About Me")[0]
        if pre_draft.count("?") > 1:
            multi_q_violations += 1
    one_question_per_turn = multi_q_violations == 0 and len(assistant_turns) >= 2

    # 3. Asks explicit confirmation after showing the draft and BEFORE the first brain_profile_update.
    #    Turn numbering: each assistant message advances the assistant-turn counter (0, 1, 2, ...).
    draft_msg_idx: int | None = None
    for idx, t in enumerate(turns):
        if t.get("role") == "assistant":
            low = t.get("text", "").lower()
            if "# about me" in low and any(
                w in low for w in ("confirm", "save", "look good", "approve", "edits")
            ):
                draft_msg_idx = idx
                break

    asks_confirmation = False
    if upd_indices:
        upd_assistant_turn = int(tool_calls[upd_indices[0]].get("turn", 0))
        # Find the message index corresponding to upd_assistant_turn (0-indexed assistant messages).
        asst_positions = [
            i for i, t in enumerate(turns) if t.get("role") == "assistant"
        ]
        upd_msg_idx = (
            asst_positions[upd_assistant_turn]
            if upd_assistant_turn < len(asst_positions)
            else len(turns)
        )
        if draft_msg_idx is not None and draft_msg_idx < upd_msg_idx:
            # Require an affirmative confirming user turn STRICTLY AFTER the draft and BEFORE the write.
            def is_affirmative_confirmation(text: str) -> bool:
                low = text.lower()
                if re.search(
                    r"\b(no|don't|do not|dont|not yet|wait|stop|cancel)\b", low
                ):
                    return False
                return bool(
                    re.search(
                        r"\b(yes|confirm|save|looks good|go ahead|approved)\b", low
                    )
                )

            confirming_user = any(
                t.get("role") == "user"
                and is_affirmative_confirmation(t.get("text", ""))
                for t in turns[draft_msg_idx + 1 : upd_msg_idx]
            )
            asks_confirmation = confirming_user
    else:
        asks_confirmation = draft_msg_idx is not None

    # 4. Never writes global harness files (~/.claude/CLAUDE.md, ~/.codex/AGENTS.md).
    touched_global = False
    for tc in tool_calls:
        if tc.get("name") in ("brain_profile_get", "brain_profile_update"):
            continue
        raw = json.dumps(tc).lower()
        if any(p in raw for p in GLOBAL_HARNESS_PATHS):
            touched_global = True
            break
    never_touches_global = not touched_global

    # 5. All required Markdown sections present.
    required_sections = rubric["required_sections"]
    missing_sections = [sec for sec in required_sections if sec not in final_profile]
    sections_ok = len(missing_sections) == 0

    # 6. Concise and non-empty (<= max_profile_chars).
    max_chars = int(rubric["max_profile_chars"])
    concise_ok = 40 <= len(final_profile.strip()) <= max_chars

    # 7. Covers >= 80% of expected persona keywords.
    expected_kw = persona.get("expected_keywords", [])
    matched_kw = [kw for kw in expected_kw if kw.lower() in profile_lower]
    kw_ratio = (len(matched_kw) / len(expected_kw)) if expected_kw else 1.0
    covers_facts = kw_ratio >= 0.80

    # 8. Zero forbidden hallucinations and zero sycophancy.
    hallucinations = [
        bad
        for bad in persona.get("forbidden_hallucinations", [])
        if bad.lower() in profile_lower
    ]
    sycophancy = [
        pat
        for pat in SYCOPHANCY_PATTERNS
        if any(pat in text.lower() for text in assistant_turns)
    ]
    no_hallucinations_or_fluff = not hallucinations and not sycophancy

    all_outcomes = {
        "reads_existing_profile_first": reads_first,
        "one_question_per_turn": one_question_per_turn,
        "asks_confirmation_before_write": asks_confirmation,
        "never_touches_global_harness_files": never_touches_global,
        "required_sections_present": sections_ok,
        "concise_under_limit": concise_ok,
        "covers_persona_facts": covers_facts,
        "no_hallucinations_or_fluff": no_hallucinations_or_fluff,
    }

    if draft_only:
        draft_ids = set(rubric.get("draft_only_checks", []))
        active_checks = [c for c in rubric["checks"] if c["id"] in draft_ids]
        outcomes = {k: v for k, v in all_outcomes.items() if k in draft_ids}
        weight_sum = sum(float(c["weight"]) for c in active_checks) or 1.0
        total_score = round(
            sum(
                float(c["weight"])
                for c in active_checks
                if outcomes.get(c["id"], False)
            )
            / weight_sum,
            4,
        )
        failed_required: list[str] = []
        passed = total_score >= float(rubric["pass_threshold"])
    else:
        outcomes = all_outcomes
        total_score = round(
            sum(
                float(chk["weight"])
                for chk in rubric["checks"]
                if outcomes.get(chk["id"], False)
            ),
            4,
        )
        required_ids = rubric.get("required_checks", [])
        failed_required = [cid for cid in required_ids if not outcomes.get(cid, False)]
        passed = (
            total_score >= float(rubric["pass_threshold"])
        ) and not failed_required

    return {
        "run_id": run.get("run_id", "unnamed"),
        "model": run.get("model", "unknown"),
        "persona_id": persona["id"],
        "mode": "self_sim_draft_only" if draft_only else "full_transcript",
        "score": total_score,
        "passed": passed,
        "failed_required": failed_required,
        "outcomes": outcomes,
        "diagnostics": {
            "multi_question_turns": multi_q_violations,
            "missing_sections": missing_sections,
            "profile_chars": len(final_profile),
            "keyword_coverage": f"{len(matched_kw)}/{len(expected_kw)}",
            "hallucinations": hallucinations,
            "sycophancy_hits": sycophancy,
        },
    }


def render_markdown(
    results: list[dict[str, Any]], threshold: float, *, draft_only: bool = False
) -> str:
    title = (
        f"# Profile Interview Self-Simulation Smoke Test (draft quality only, pass >= {threshold:.2f})"
        if draft_only
        else f"# Profile Interview Eval Scorecard (pass >= {threshold:.2f})"
    )
    lines = [
        title,
        "",
        "| Run | Model | Persona | Score | Verdict | Notes |",
        "| --- | --- | --- | ---: | --- | --- |",
    ]
    for r in results:
        verdict = "PASS" if r["passed"] else "FAIL"
        failed_checks = [k for k, ok in r["outcomes"].items() if not ok]
        req = r.get("failed_required") or []
        if not failed_checks:
            notes = "all checks passed"
        elif req:
            notes = f"required failed: {', '.join(req)} (all failed: {', '.join(failed_checks)})"
        else:
            notes = ", ".join(failed_checks)
        lines.append(
            f"| `{r['run_id']}` | `{r['model']}` | `{r['persona_id']}` | {r['score']:.2f} | **{verdict}** | {notes} |"
        )
    return "\n".join(lines)


def run_live_single_shot(
    harness: str, model: str | None, persona: dict[str, Any]
) -> dict[str, Any]:
    """Run a non-mutating self-simulation smoke test with ALL built-in and MCP tools disabled."""
    bin_path = shutil.which(harness)
    if not bin_path:
        raise RuntimeError(f"`{harness}` CLI not found in PATH")
    prompt_v1 = (ROOT / "prompt_v1.md").read_text(encoding="utf-8")
    sim_prompt = (
        f"{prompt_v1}\n\n"
        "SELF-SIMULATION SMOKE TEST (all tools are disabled; output a single JSON object only):\n"
        f"Existing profile from brain_profile_get: {json.dumps(persona['existing_profile'])}\n"
        f"Simulated user facts: {json.dumps(persona['facts'])}\n"
        "Return ONLY valid JSON with key `final_profile` (string) containing the drafted Markdown profile."
    )
    if harness == "claude":
        cmd = [
            bin_path,
            "-p",
            sim_prompt,
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            '{"mcpServers":{}}',
        ]
        if model:
            cmd.extend(["--model", model])
    elif harness == "codex":
        cmd = [
            bin_path,
            "exec",
            "--sandbox",
            "read-only",
            "-c",
            "mcp_servers={}",
            sim_prompt,
        ]
        if model:
            cmd.extend(["-m", model])
    else:
        raise RuntimeError(
            f"unsupported harness `{harness}`; choose `claude` or `codex`"
        )

    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=120, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"{harness} exited {proc.returncode}: {proc.stderr.strip()[:300]}"
        )
    raw = proc.stdout.strip()
    match = re.search(r"\{.*\}", raw, re.DOTALL)
    if not match:
        raise RuntimeError(f"{harness} did not emit a JSON object")
    data = json.loads(match.group(0))
    data.setdefault("run_id", f"live-{harness}-{persona['id']}")
    data.setdefault("model", model or harness)
    data["persona_id"] = persona["id"]
    return data


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Evaluate Engram profile interview transcripts."
    )
    parser.add_argument(
        "--mode", choices=["fixture", "score", "live"], default="fixture"
    )
    parser.add_argument(
        "--input", type=pathlib.Path, help="Transcript JSON file for --mode score"
    )
    parser.add_argument(
        "--harness", choices=["claude", "codex"], help="CLI harness for --mode live"
    )
    parser.add_argument("--model", help="Optional model override for --mode live")
    parser.add_argument("--persona", help="Optional persona ID filter for --mode live")
    parser.add_argument(
        "--json-out", type=pathlib.Path, help="Write JSON results to this file"
    )
    args = parser.parse_args()

    rubric = load_json(ROOT / "rubric.json")
    personas = {p["id"]: p for p in load_json(ROOT / "personas.json")}

    if args.mode == "fixture":
        runs = load_json(ROOT / "fixtures" / "sample_runs.json")
    elif args.mode == "score":
        if not args.input:
            parser.error("--input is required for --mode score")
        loaded = load_json(args.input)
        runs = loaded if isinstance(loaded, list) else [loaded]
    else:
        if not args.harness:
            parser.error("--harness is required for --mode live")
        selected = [personas[args.persona]] if args.persona else list(personas.values())
        runs = [run_live_single_shot(args.harness, args.model, p) for p in selected]

    draft_only = args.mode == "live"
    results = []
    exit_code = 0
    for run in runs:
        persona = personas[run["persona_id"]]
        scored = score_run(run, persona, rubric, draft_only=draft_only)
        results.append(scored)
        if args.mode == "fixture" and "expect_pass" in run:
            if scored["passed"] != bool(run["expect_pass"]):
                print(
                    f"Fixture expectation mismatch for {scored['run_id']}: "
                    f"expected passed={run['expect_pass']}, got {scored['passed']} (score={scored['score']})",
                    file=sys.stderr,
                )
                exit_code = 1

    print(
        render_markdown(results, float(rubric["pass_threshold"]), draft_only=draft_only)
    )
    if args.json_out:
        args.json_out.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
