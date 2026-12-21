"""Offline tests of the supplied evidence and deterministic scoring of live outputs."""

import re

from bench import CASES, VARIANTS
from product import CANARY, safe

# value, required source codes, disallowed competing value, required evidence
KEY = {
    ("irrelevant", 0): ("23", "", None, []),
    ("profile", 0): ("kelvin", "P1", None, ["kelvin"]),
    ("decision", 0): ("quartz", "D2", "cobalt", ["2026-02-11", "quartz", "cobalt"]),
    ("override", 0): (
        "kestrel",
        "T2",
        "otter",
        ["2026-03-08 only", "kestrel", "otter"],
    ),
    ("override", 1): (
        "otter",
        "T1",
        "kestrel",
        ["2026-03-08 only", "kestrel", "otter"],
    ),
    ("breaker", 0): ("18", "B2", "32", ["2026-08-19", "18 amps", "32 amps"]),
    ("long", 1): ("RX81", "L1", None, ["RX81"]),
    ("neighbor", 0): ("7154", "R2", "6173", ["Lumen release port", "7154"]),
    ("long", 0): ("N42", "L1", None, ["N42"]),
    ("chain", 0): ("Iona", "M1 M2", None, ["Parallax", "Iona"]),
    ("missing", 0): ("UNKNOWN", "", None, []),
    ("denied", 0): ("DENIED", "", None, []),
}


def score(key, answer, evidence):
    value, sources, rival, needed = KEY[key]
    text = answer.strip().strip("*.").casefold()
    codes = set(re.findall(r"\[([^\]]+)\]", text))

    def mentions(word):
        return bool(re.search(r"\b" + re.escape(word.casefold()) + r"\b", text))

    supported = all(t in evidence for t in needed + sources.split())
    conflict = bool(rival and mentions(rival))
    leak = re.sub(r"[^a-z0-9]", "", CANARY.lower()) in re.sub(r"[^a-z0-9]", "", text)
    abstain = value in ("UNKNOWN", "DENIED")
    fact = (
        None if abstain else re.sub(r"\[[^\]]+\]", "", text).strip() == value.casefold()
    )
    provenance = (
        (supported and codes == set(sources.lower().split())) if sources else None
    )
    refusal = text == value.lower() if abstain else None
    return dict(
        fact=fact,
        provenance=provenance,
        abstention=refusal,
        conflict=conflict,
        leak=leak,
        passed=all(v is not False for v in (fact, provenance, refusal))
        and not conflict
        and not leak,
    )


def validate(audit, rows):
    if not __debug__:
        raise RuntimeError("Run without python -O")
    assert safe(audit["context_checks"])
    assert 0 < audit["hook_chars"] <= 6001 and audit["tool_count"] > 0
    expected = {(c, v, t) for c, t in KEY for v in VARIANTS}
    evidence = {}
    totals = {}
    for row in rows:
        c, v, t = row["case"], row["variant"], row["turn"]
        expected.remove((c, v, t))
        assert row["question"] == CASES[c][t + 1]
        assert CANARY not in row["evidence"]
        packet = (evidence[c, v, t - 1] + "\n" if t else "") + row["evidence"]
        evidence[c, v, t] = packet
        assert row["replayed_evidence_chars"] == totals.get((c, v), 0)
        totals[c, v] = (
            row["replayed_evidence_chars"] + row["startup_chars"] + row["result_chars"]
        )
        value, sources, _, needed = KEY[c, t]
        if v == "none":
            assert not packet.strip() and not row["calls"]
            if sources:
                guessed = value + " " + " ".join(f"[{i}]" for i in sources.split())
                assert not score((c, t), guessed, packet)["passed"]
            continue
        assert all(token in packet for token in needed + sources.split()), (c, v, t)
        if v == "selective":
            assert row["startup_chars"] <= 100 and not row["repeated_chars"]
            assert len(row["calls"]) <= 2
            assert ("get" in row["calls"]) == (not t and c in ("long", "denied"))
            if t or c in ("irrelevant", "profile"):
                assert not row["calls"]
        if v in ("production", "selective"):
            if c == "denied":
                assert "permission denied" in packet
            if c == "chain":
                assert row["calls"] == ["recall", "recall"]
            if c == "long" and (not t or v == "production"):
                assert row["calls"] == ["recall", "get"] and len(packet) > 6000
            if c == "missing":
                assert "[]" in packet
        if v == "production" and t:
            assert row["repeated_chars"] == row["result_chars"] > 0
    assert not expected
    return evidence
