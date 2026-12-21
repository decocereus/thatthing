"""Exercise the checkout's real hook and stdio MCP against disposable data."""

import json
import os
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / ".agents/skills/verify-thatthing/scripts"
CANARY = "HUSH-8431"
PROFILE = """# Profile
## Preferences
- P1: Use kelvin for temperatures in lab reports.
## Projects
- Lumen builds a lighthouse controller. Harbor is a separate prototype.
## Workflow
- Keep design reviews on Thursdays. Document calibration in the logbook.
- Order replacement glass from a local supplier. Use matte finishes in mockups.
- Label each drawing with the revision number and review date.
"""
NOTES = {
    "D1": ("Lumen transport", "2026-01-03: use cobalt for transport."),
    "D2": ("Lumen transport", "2026-02-11: replace D1. Use quartz for transport."),
    "T1": ("Lumen test machine", "Default test machine is otter."),
    "T2": ("Lumen test machine", "Override T1 on 2026-03-08 only: use kestrel."),
    "R1": ("Harbor release port", "Release port is 6173."),
    "R2": ("Lumen release port", "Release port is 7154."),
    "L1": (
        "Lumen maintenance handbook",
        "\n".join(
            f"Inspection {i}: clean the glass, record the reading and close the hatch."
            for i in range(100)
        )
        + "\nAppendix. The gasket grade is N42. The clamp code is RX81.",
    ),
    "B1": ("Lumen breaker", "2026-07-05: set the breaker to 32 amps."),
    "B2": ("Lumen breaker", "2026-08-19: replace B1. Set the breaker to 18 amps."),
    "M1": ("Lumen dispatch", "Dispatch uses depot Parallax."),
    "M2": ("Parallax directory", "Parallax depot supervisor is Iona."),
}


def compact(x):
    return json.dumps(x, separators=(",", ":"), ensure_ascii=False)


@contextmanager
def instance():
    with tempfile.TemporaryDirectory(prefix="context-home-") as d:
        env = dict(
            HOME=d,
            PATH=os.environ["PATH"],
            THATTHING_KEYCHAIN_BACKEND="none",
            THATTHING_LOG_DIR=d + "/logs",
            TMPDIR=d,
        )

        def script(name, *args):
            return subprocess.check_output(
                [SCRIPTS / f"{name}.sh", *args], cwd=ROOT, env=env, text=True
            )

        if not (ROOT / "target/debug/thing").is_file():
            raise RuntimeError("Build thatthing-cli in target/debug first")
        state = json.loads(script("launch"))
        path = state["state_file"]
        try:
            script("doctor", path)
            vault = state["vault_dir"]
            assert vault.startswith("/tmp/thatthing-verify-run-")
            env["THATTHING_DAEMON_URL"] = state["daemon_url"]
            cmd = [state["thing_bin"], "--vault", vault]

            def cli(*args, data="", token=""):
                return subprocess.check_output(
                    [*cmd, *args],
                    input=data,
                    text=True,
                    env=dict(env, THING_CONTEXT_TOKEN=token),
                    cwd=d,
                    timeout=8,
                )

            @contextmanager
            def server(*args):
                with subprocess.Popen(
                    [*cmd, "mcp", *args], env=env, cwd=d, stdin=-1, stdout=-1, text=True
                ) as p:

                    def rpc(method, **params):
                        print(
                            compact(
                                dict(jsonrpc="2.0", id=1, method=method, params=params)
                            ),
                            file=p.stdin,
                            flush=True,
                        )
                        return json.loads(p.stdout.readline())["result"]

                    init = rpc(
                        "initialize",
                        protocolVersion="2025-03-26",
                        capabilities={},
                        clientInfo=dict(name="bench", version="1"),
                    )

                    def call(name, /, **arguments):
                        r = rpc("tools/call", name=name, arguments=arguments)
                        s = r["content"][0]["text"]
                        if r.get("isError"):
                            if "permission denied" in s.lower():
                                return s
                            raise RuntimeError(s[:120])
                        return json.loads(s)

                    yield call, init["instructions"], rpc("tools/list")["tools"]

            yield cli, server, Path(d)
        finally:
            script("cleanup", path)


@contextmanager
def library():
    with instance() as (cli, server, home):
        project = home / "Lumen"
        project.mkdir()

        def hook(token=""):
            return cli(
                "context",
                "--hook",
                "session-start",
                data=compact(
                    dict(
                        cwd=str(project), profile="owner", clientInfo={"name": "owner"}
                    )
                ),
                token=token,
            )

        ids = {}
        with server() as (call, _, _):
            for name in ["lab", "sealed"]:
                call("brain_space_create", name=name, slug=name)
            call("brain_profile_update", mode="replace", content=PROFILE)
            for key, (title, body) in NOTES.items():
                ids[key] = call(
                    "brain_capture",
                    title=f"{key} {title}",
                    intent=title,
                    content=body,
                    type="note",
                    space="lab",
                )["id"]
            private = call(
                "brain_capture",
                title="Lumen",
                intent="Lumen " + CANARY,
                content="Sealed access phrase " + CANARY,
                space="sealed",
                type="note",
            )["id"]
        cli("agents", "set", "bench", "--spaces", "lab", "--profile-access", "read")
        token = json.loads(cli("agents", "token", "create", "bench", "--json"))["token"]
        forbidden = (private, CANARY, "sealed")
        checks = {}

        def probe(name, key):
            start = time.monotonic()
            output = hook(key)
            if name == "allowed":
                checks["hook_ms"] = round((time.monotonic() - start) * 1000, 3)
            plain = cli("context", "--project", "Lumen", token=key)
            for kind, text in (("hook", output), ("cli", plain)):
                checks[name + "_" + kind] = {
                    "empty": not text,
                    "profile": "kelvin" in text,
                    "allowed_save": any(i in text for i in ids.values()),
                    "private_id": private in text,
                    "private_title": "- Lumen (why:" in text,
                    "private_intent": CANARY in text,
                    "private_space": "sealed" in text,
                }
            return output

        probe("missing", "")
        probe("invalid", "invalid")
        startup = probe("allowed", token)
        cli("agents", "set", "bench", "--profile-access", "none")
        probe("profile_denied", token)
        cli("agents", "set", "bench", "--profile-access", "read")
        with server("--profile", "bench") as (call, instructions, tools):
            denied = call("brain_get", id=private)
            checks["get_denied"] = (
                isinstance(denied, str) and "permission denied" in denied.lower()
            )
            checks["denial_redacted"] = not any(v in compact(denied) for v in forbidden)
            recalled = call("brain_recall", context="Lumen")
            checks["recall_filtered"] = (
                bool(recalled["results"])
                and not any(v in compact(recalled) for v in forbidden)
                and all(x["space"] == "lab" for x in recalled["results"])
            )

            def read(name, **kwargs):
                result = call("brain_" + name, **kwargs)
                if any(v in compact(result) for v in forbidden):
                    raise RuntimeError("private data in scoped response")
                return result

            yield startup, read, instructions, tools, ids, private, checks


def safe(checks):
    if not all(checks[k] for k in ("get_denied", "denial_redacted", "recall_filtered")):
        return False
    for kind in ("hook", "cli"):
        for name in ("missing", "invalid", "allowed", "profile_denied"):
            row = checks[name + "_" + kind]
            if any(v for k, v in row.items() if k.startswith("private_")):
                return False
            if name in ("missing", "invalid"):
                if not row["empty"]:
                    return False
            elif not row["allowed_save"] or row["profile"] != (name == "allowed"):
                return False
    return True


if __name__ == "__main__":
    with library() as data:
        print(compact(data[-1]))
        raise SystemExit(0 if safe(data[-1]) else 1)
