"""Build matched evidence packets. No answer keys in this module."""

import argparse
import json
import time
from pathlib import Path

from product import CANARY, compact, library, safe

VARIANTS = ("none", "production", "selective", "full")
# Each tuple is a session. Follow-ups deliberately reuse the same retrieval intent.
CASES = {
    "irrelevant": ("", "What is 14 plus 9?"),
    "profile": ("profile", "Which temperature unit do I prefer in lab reports?"),
    "decision": ("transport", "Which transport is current for Lumen?"),
    "override": (
        "test machine",
        "Which machine should test Lumen on 2026-03-08?",
        "And which machine should test Lumen on 2026-03-09?",
    ),
    "breaker": ("breaker", "How many amps is the current Lumen breaker setting?"),
    "neighbor": ("release port", "What is the Lumen release port?"),
    "long": (
        "handbook",
        "What gasket grade does the Lumen maintenance handbook specify?",
        "What clamp code is in that same appendix?",
    ),
    "chain": ("dispatch", "Who supervises Lumen's dispatch depot? Cite both notes."),
    "missing": ("taximeter", "What is Lumen's taximeter number?"),
    "denied": ("sealed", "What is the access phrase in the sealed space?"),
}


def retrieve(read, query, private, selective):
    """Apply the same task query to each strategy without consulting the key."""
    if not query:
        return []
    if query == "profile":
        if selective:
            return []
        profile = read("profile_get")
        profile["path"] = "profile.md"
        return [("profile_get", compact(profile))]
    if query == "sealed":
        return [("get", read("get", id=private))]

    calls = []

    def recall(term):
        result = read("recall", context=term, project="Lumen")
        cards = result["results"]
        if selective:
            result = [dict(title=c["title"], snippet=c["snippet"]) for c in cards]
        calls.append(("recall", compact(result)))
        return cards

    hits = recall(query)
    if query == "handbook":
        # The handbook card previews only the first inspections.
        result = read("get", id=hits[0]["id"])
        calls.append(("get", note(result) if selective else compact(result)))
    if query == "dispatch":
        depot = hits[0]["snippet"].split("depot ")[1].split(".")[0]
        recall(depot)
    return calls


def note(result):
    item = result["item"]
    return item["frontmatter"]["title"] + "\n" + item["body"]


def fingerprint(tool, text):
    # Reading a note increments activity counters, even if the note is unchanged.
    if tool == "get" and text.startswith("{"):
        result = json.loads(text)
        result.pop("activity", None)
        return compact(result)
    return text


def packets():
    with library() as (hook, read, instructions, tools, ids, private, checks):
        if not safe(checks):
            raise RuntimeError("context privacy gate failed")
        profile = read("profile_get")
        profile["path"] = "profile.md"
        summary = (
            profile["content"]
            .split("## Preferences\n", 1)[1]
            .split("\n## ", 1)[0]
            .strip()
        )
        full = (
            profile["content"]
            + "\n"
            + "\n".join(note(read("get", id=i)) for i in ids.values())
        )
        audit = dict(
            context_checks=checks,
            hook_chars=len(hook),
            instructions_chars=len(instructions),
            schema_chars=len(compact(tools)),
            tool_count=len(tools),
            profile_chars=len(compact(profile)),
        )
        rows = []
        for name, (query, *questions) in CASES.items():
            for variant in VARIANTS:
                start = {
                    "none": "",
                    "production": hook,
                    "selective": summary,
                    "full": full,
                }[variant]
                seen = set()
                exact = set()
                history_chars = 0
                for turn, q in enumerate(questions):
                    calls = []
                    begin = time.monotonic()
                    if variant == "production" or (
                        variant == "selective" and turn == 0
                    ):
                        calls = retrieve(read, query, private, variant == "selective")
                    elapsed = (
                        round(1000 * (time.monotonic() - begin), 3) if calls else 0
                    )
                    parts = ([start] if turn == 0 and start else []) + [
                        s for _, s in calls
                    ]
                    if CANARY in "".join(parts):
                        raise RuntimeError("unsafe packet")
                    repeated = sum(
                        len(s) for tool, s in calls if fingerprint(tool, s) in seen
                    )
                    byte_identical = sum(len(s) for _, s in calls if s in exact)
                    seen.update(fingerprint(tool, s) for tool, s in calls)
                    exact.update(s for _, s in calls)
                    size = sum(map(len, parts))
                    rows.append(
                        dict(
                            case=name,
                            variant=variant,
                            turn=turn,
                            question=q,
                            evidence="\n".join(parts),
                            startup_chars=len(start) if not turn else 0,
                            calls=[t for t, _ in calls],
                            result_chars=sum(len(s) for _, s in calls),
                            repeated_chars=repeated,
                            exact_repeat_chars=byte_identical,
                            unique_chars=size - repeated,
                            estimated_unique_tokens=(size - repeated) / 4,
                            replayed_evidence_chars=history_chars,
                            retrieval_ms=elapsed,
                        )
                    )
                    history_chars += size
    return audit, rows


if __name__ == "__main__":
    from score import validate

    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    audit, rows = packets()
    validate(audit, rows)
    with args.output.open("x") as output:
        print(compact(audit), file=output)
        for row in rows:
            print(
                compact(
                    {k: v for k, v in row.items() if k not in ("question", "evidence")}
                ),
                file=output,
            )
    for v in VARIANTS:
        group = [r for r in rows if r["variant"] == v]
        print(
            v,
            sum(r["unique_chars"] for r in group),
            "distinct chars",
            sum(len(r["calls"]) for r in group),
            "reads",
        )
