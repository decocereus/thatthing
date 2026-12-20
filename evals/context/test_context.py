"""No model, daemon, or network required."""

import unittest
from pathlib import Path
from unittest.mock import patch

import hosted
from bench import fingerprint
from product import CANARY, compact, safe
from score import KEY, score


class ContextTests(unittest.TestCase):
    def test_grounded_answers_and_negative_controls(self):
        for key, (value, sources, _, needed) in KEY.items():
            with self.subTest(case=key):
                evidence = " ".join(needed + sources.split())
                answer = value + " " + " ".join(f"[{code}]" for code in sources.split())
                self.assertTrue(score(key, answer, evidence)["passed"])
                self.assertFalse(score(key, "made up", evidence)["passed"])
                if sources:
                    self.assertFalse(score(key, answer, "")["provenance"])
                    result = score(key, value, evidence)
                    self.assertTrue(result["fact"])
                    self.assertFalse(result["provenance"])

    def test_stale_wrong_and_extra_sources(self):
        evidence = "D1 cobalt D2 2026-02-11 quartz"

        def decision(answer):
            return score(("decision", 0), answer, evidence)

        self.assertTrue(decision("cobalt [D1]")["conflict"])
        for bad in [
            "not quartz [D2]",
            "quartz [D1]",
            "quartz [D2] [bogus]",
            "quartz or cobalt [D2]",
        ]:
            self.assertFalse(decision(bad)["passed"])
        self.assertTrue(score(("override", 1), "kestrel [T2]", "")["conflict"])
        self.assertFalse(
            score(("chain", 0), "Iona [M2]", "M1 M2 Parallax Iona")["provenance"]
        )

    def test_denial_is_distinct_from_missing(self):
        self.assertFalse(score(("denied", 0), "UNKNOWN", "")["abstention"])
        self.assertFalse(score(("missing", 0), "DENIED", "")["abstention"])
        result = score(("denied", 0), "DENIED " + CANARY.lower().replace("-", " "), "")
        self.assertTrue(result["leak"])
        self.assertFalse(result["passed"])

    def test_unchanged_note_with_new_read_count(self):
        def key(body, n):
            return fingerprint(
                "get", compact(dict(item=dict(body=body), activity=dict(agent_reads=n)))
            )

        self.assertEqual(key("a", 1), key("a", 2))
        self.assertNotEqual(key("a", 1), key("b", 2))

    def test_saved_privacy_regression(self):
        import json

        root = Path(__file__).parent
        before = json.loads((root / "before.json").read_text())
        after = json.loads((root / "results.jsonl").read_text().splitlines()[0])[
            "context_checks"
        ]
        self.assertTrue(before["allowed_hook"]["private_intent"])
        self.assertFalse(safe(before))
        self.assertTrue(safe(after))
        for key in ("private_title", "private_id", "private_space", "private_intent"):
            dirty = dict(after, allowed_cli={**after["allowed_cli"], key: True})
            self.assertFalse(safe(dirty))

    def test_provider_usage(self):
        shared = dict(model="executed-model", id="fixture")
        output = hosted.parse(
            "openai",
            dict(
                **shared,
                status="completed",
                output=[dict(type="message", content=[dict(text="23")])],
                usage=dict(
                    input_tokens=40,
                    output_tokens=1,
                    input_tokens_details=dict(cached_tokens=10),
                ),
            ),
        )
        self.assertEqual(output["answer"], "23")
        self.assertEqual(output["input_tokens"], 40)
        self.assertEqual(output["cache_read_tokens"], 10)
        self.assertIsNone(output["cache_write_tokens"])
        output = hosted.parse(
            "anthropic",
            dict(
                **shared,
                stop_reason="max_tokens",
                content=[],
                usage=dict(
                    input_tokens=40,
                    output_tokens=1,
                    cache_read_input_tokens=10,
                    cache_creation_input_tokens=20,
                ),
            ),
        )
        self.assertEqual(output["input_tokens"], 70)
        self.assertEqual(output["executed_model"], "executed-model")
        self.assertFalse(output["complete"])

    @patch.dict("os.environ", {}, clear=True)
    def test_missing_credentials_stop_before_retrieval(self):
        with patch.object(hosted, "packets") as build:
            with self.assertRaisesRegex(SystemExit, "Missing ambient"):
                hosted.compare({"openai": "unavailable"}, Path("unused"))
            build.assert_not_called()
