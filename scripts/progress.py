#!/usr/bin/env python3
"""Build docs/progress/index.html from docs/progress/roadmap.json and live git state.

  python3 scripts/progress.py               build once
  python3 scripts/progress.py --watch       rebuild whenever HEAD, the working tree or the roadmap changes
  python3 scripts/progress.py --install     add git hooks that rebuild after commit, merge, checkout and rebase
  python3 scripts/progress.py --install-agent   also run --watch in the background through launchd
  python3 scripts/progress.py --uninstall   remove the hooks and the launchd agent

An open copy of the page reloads itself when the build changes, because it polls stamp.js.
"""
from __future__ import annotations

import hashlib
import html
import json
import os
import re
import subprocess
import sys
import time
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "docs" / "progress"
ROADMAP = OUT_DIR / "roadmap.json"
PAGE = OUT_DIR / "index.html"
STAMP = OUT_DIR / "stamp.js"
HOOK_MARK = "# engram-progress"
HOOKS = ("post-commit", "post-merge", "post-checkout", "post-rewrite")
AGENT_LABEL = "dev.engram.progress"
AGENT_PLIST = Path.home() / "Library" / "LaunchAgents" / f"{AGENT_LABEL}.plist"
CODE_EXT = {".rs", ".swift", ".m", ".h", ".tla", ".sh", ".py", ".js", ".ts"}
WEIGHT = {"done": 1.0, "in_progress": 0.5, "planned": 0.0}
LABEL = {"done": "Done", "in_progress": "In progress", "planned": "Planned", "dropped": "Dropped"}


def git(*args: str) -> str:
    res = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)
    return res.stdout if res.returncode == 0 else ""


# ---------- data ----------

def commits() -> list[dict]:
    out = git("log", "--reverse", "--format=%H%x1f%h%x1f%aI%x1f%s")
    rows = []
    for line in out.splitlines():
        full, short, date, subject = line.split("\x1f", 3)
        rows.append({"sha": full, "short": short, "date": datetime.fromisoformat(date), "subject": subject})
    return rows


def dirty_paths() -> list[tuple[str, str]]:
    rows = []
    for line in git("status", "--porcelain", "--untracked-files=all").splitlines():
        code, path = line[:2], line[3:]
        if " -> " in path:
            path = path.split(" -> ", 1)[1]
        if path.startswith("docs/progress/index.html") or path.startswith("docs/progress/stamp.js"):
            continue
        rows.append((code.strip() or "M", path))
    return rows


def test_count(rev: str | None) -> int:
    args = ["grep", "-cE", r"#\[(tokio::)?test"]
    if rev:
        args.append(rev)
    out = git(*args, "--", "crates")
    return sum(int(line.rsplit(":", 1)[1]) for line in out.splitlines() if line.rsplit(":", 1)[-1].isdigit())


def code_by_area() -> list[tuple[str, int]]:
    files = git("ls-files", "-co", "--exclude-standard").splitlines()
    areas: dict[str, int] = {}
    for f in files:
        p = Path(f)
        if p.suffix not in CODE_EXT or f.startswith("docs/progress/"):
            continue
        parts = p.parts
        if parts[0] == "crates" and len(parts) > 2:
            area = f"crates/{parts[1]}"
        elif parts[0] == "apps" and len(parts) > 2:
            area = f"apps/{parts[1]}"
        elif parts[0] in (".agents", ".claude"):
            if parts[0] == ".claude":
                continue  # symlinks to .agents
            area = "verification skills"
        elif parts[0] == "scripts":
            area = "scripts"
        else:
            continue
        try:
            with open(ROOT / f, "rb") as fh:
                areas[area] = areas.get(area, 0) + sum(1 for _ in fh)
        except OSError:
            pass
    return sorted(areas.items(), key=lambda kv: -kv[1])


def resolve(roadmap: dict, log: list[dict], dirty: list[tuple[str, str]]) -> None:
    dirty_set = [p for _, p in dirty]
    for phase in roadmap["phases"]:
        for item in phase["items"]:
            item["evidence"] = ""
            item["done_at"] = None
            item["files"] = []
            if item.get("status") == "dropped":
                item["state"] = "dropped"
                item["evidence"] = "dropped"
                continue
            if item.get("commit"):
                rx = re.compile(item["commit"])
                hit = next((c for c in log if rx.search(c["subject"])), None)
                if hit:
                    item["state"], item["done_at"], item["evidence"] = "done", hit, hit["short"]
                    continue
            fm = item.get("file_match")
            if fm:
                target = ROOT / fm["file"]
                text = target.read_text(errors="ignore") if target.exists() else ""
                if re.search(fm["pattern"], text):
                    item["state"], item["evidence"] = fm.get("then", "done"), "model passes"
                    continue
                item["evidence"] = "model fails"
            touched = [p for p in dirty_set for prefix in item.get("paths", []) if p == prefix or p.startswith(prefix.rstrip("/") + "/")]
            if touched:
                item["state"], item["files"] = "in_progress", sorted(set(touched))
                item["evidence"] = f"{len(item['files'])} uncommitted file{'s' if len(item['files']) != 1 else ''}"
                continue
            if item.get("exists") and all((ROOT / p).exists() for p in item["exists"]):
                item["state"] = item.get("exists_status", "done")
                if not item["evidence"]:
                    item["evidence"] = "on disk"
                continue
            item["state"] = item.get("status", "planned")


def signature() -> str:
    h = hashlib.sha1()
    h.update(git("rev-parse", "HEAD").encode())
    h.update(git("status", "--porcelain", "--untracked-files=all").encode())
    for f in (ROADMAP, Path(__file__), ROOT / ".agents/skills/verify-engram-sync-formal/SKILL.md"):
        if f.exists():
            h.update(f.read_bytes())
    return h.hexdigest()[:16]


# ---------- rendering ----------

def esc(s: object) -> str:
    return html.escape(str(s), quote=True)


def cell(state: str, tip: str) -> str:
    return f'<span class="cell s-{state}" data-tip="{esc(tip)}"></span>'


def spark(points: list[tuple[str, float, bool]], title: str, unit: str, w: int = 400, h: int = 150) -> str:
    """Step line over commits. points: (label, value, hollow)."""
    pad_l, pad_r, pad_t, pad_b = 34, 16, 22, 26
    n = len(points)
    vmax = max([v for _, v, _ in points] + [1])
    top = vmax * 1.15
    xs = [pad_l + (w - pad_l - pad_r) * (i / max(n - 1, 1)) for i in range(n)]
    ys = [pad_t + (h - pad_t - pad_b) * (1 - v / top) for _, v, _ in points]
    base = h - pad_b
    d = f"M{xs[0]:.1f},{ys[0]:.1f}"
    for i in range(1, n):
        d += f" H{xs[i]:.1f} V{ys[i]:.1f}"
    area = d + f" V{base} H{xs[0]:.1f} Z"
    grid = ""
    for frac in (0.5, 1.0):
        gv = vmax * frac
        gy = pad_t + (h - pad_t - pad_b) * (1 - gv / top)
        grid += f'<line class="grid" x1="{pad_l}" x2="{w - pad_r}" y1="{gy:.1f}" y2="{gy:.1f}"/>'
        grid += f'<text class="axis" x="{pad_l - 6}" y="{gy + 3:.1f}" text-anchor="end">{round(gv)}</text>'
    dots = ""
    for i, (label, v, hollow) in enumerate(points):
        tip = f"{label}: {round(v)} {unit}"
        dots += (f'<g class="hit" data-tip="{esc(tip)}"><rect x="{xs[i] - 12:.1f}" y="{pad_t - 10}" width="24" height="{base - pad_t + 10}" fill="transparent"/>'
                 f'<circle class="{"dot hollow" if hollow else "dot"}" cx="{xs[i]:.1f}" cy="{ys[i]:.1f}" r="4"/></g>')
        step = max(1, -(-n // 4))  # at most about 4 axis labels; hover shows the rest
        if i % step == 0 or i == n - 1:
            anchor = "start" if i == 0 else "end" if i == n - 1 else "middle"
            dots += f'<text class="axis" x="{xs[i]:.1f}" y="{h - 8}" text-anchor="{anchor}">{esc(label)}</text>'
    last = points[-1]
    dots += f'<text class="endlabel" x="{xs[-1]:.1f}" y="{ys[-1] - 10:.1f}" text-anchor="end">{round(last[1])}</text>'
    return (f'<figure class="chart"><figcaption>{esc(title)}</figcaption>'
            f'<svg viewBox="0 0 {w} {h}" role="img" aria-label="{esc(title)}">'
            f'<line class="baseline" x1="{pad_l}" x2="{w - pad_r}" y1="{base}" y2="{base}"/>{grid}'
            f'<path class="area" d="{area}"/><path class="line" d="{d}"/>{dots}</svg></figure>')


def render(roadmap: dict, log: list[dict], dirty: list[tuple[str, str]], sig: str) -> str:
    items = [it for ph in roadmap["phases"] for it in ph["items"]]
    counted = [it for it in items if it["state"] != "dropped"]
    counts = {k: sum(1 for it in items if it["state"] == k) for k in LABEL}
    pct = round(100 * sum(WEIGHT[it["state"]] for it in counted) / max(len(counted), 1))
    head = log[-1] if log else None
    branch = git("rev-parse", "--abbrev-ref", "HEAD").strip() or "?"
    now = datetime.now().astimezone()

    # waffle grouped by phase
    waffle = ""
    for ph in roadmap["phases"]:
        cells = "".join(cell(it["state"], f"{it['name']} · {LABEL[it['state']]}") for it in ph["items"])
        waffle += f'<div class="wgroup" title="{esc(ph["name"])}">{cells}</div>'
    legend = "".join(
        f'<span class="lg"><span class="cell s-{k}"></span>{LABEL[k]} <b>{counts[k]}</b></span>' for k in LABEL)

    # stats
    tests_now = test_count(None)
    areas = code_by_area()
    rust = sum(v for k, v in areas if k.startswith("crates/"))
    app = sum(v for k, v in areas if k.startswith("apps/"))
    open_findings = sum(1 for ph in roadmap["phases"] if ph["id"] == "sync" for it in ph["items"] if it["state"] != "done")
    stats = [("Commits", len(log)), ("Rust tests", tests_now), ("Rust lines", f"{rust:,}"),
             ("App lines", f"{app:,}"), ("Open sync findings", open_findings)]
    stat_html = "".join(f'<div class="stat"><div class="sv">{esc(v)}</div><div class="sk">{esc(k)}</div></div>' for k, v in stats)

    # phases
    phase_rows, phase_detail = "", ""
    for ph in roadmap["phases"]:
        live = [it for it in ph["items"] if it["state"] != "dropped"]
        done = sum(1 for it in live if it["state"] == "done")
        segs = "".join(f'<span class="seg s-{it["state"]}" data-tip="{esc(it["name"])} · {LABEL[it["state"]]}"></span>' for it in ph["items"])
        phase_rows += (f'<a class="prow" href="#p-{ph["id"]}"><span class="pname">{esc(ph["name"])}</span>'
                       f'<span class="pbar">{segs}</span><span class="pcount">{done}/{len(live)}</span></a>')
        lis = ""
        for it in ph["items"]:
            detail = f'<span class="idetail">{esc(it["detail"])}</span>' if it.get("detail") else ""
            files = ""
            if it["files"]:
                shown = "".join(f"<li>{esc(f)}</li>" for f in it["files"][:4])
                extra = f"<li>+{len(it['files']) - 4} more</li>" if len(it["files"]) > 4 else ""
                files = f'<ul class="files">{shown}{extra}</ul>'
            lis += (f'<li class="item st-{it["state"]}"><span class="cell s-{it["state"]}" aria-hidden="true"></span>'
                    f'<span class="ibody"><span class="iname">{esc(it["name"])}</span>{detail}{files}</span>'
                    f'<span class="iev">{esc(it["evidence"] or LABEL[it["state"]].lower())}</span></li>')
        note = f'<p class="pnote">{esc(ph["note"])}</p>' if ph.get("note") else ""
        phase_detail += (f'<section class="phase" id="p-{ph["id"]}"><h3>{esc(ph["name"])}<span>{done}/{len(live)}</span></h3>'
                         f'{note}<ul class="items">{lis}</ul></section>')

    # momentum: tests and items done per commit
    test_pts, done_pts = [], []
    for i, c in enumerate(log):
        test_pts.append((c["short"], test_count(c["sha"]), False))
        upto = {x["sha"] for x in log[: i + 1]}
        done_pts.append((c["short"], sum(1 for it in counted if it["done_at"] and it["done_at"]["sha"] in upto), False))
    if dirty:
        test_pts.append(("now", tests_now, True))
        done_pts.append(("now", counts["done"], True))
    charts = spark(test_pts, "Rust tests per commit", "tests") + spark(done_pts, "Roadmap items done per commit", "items")

    # timeline
    closed: dict[str, list[str]] = {}
    for it in items:
        if it["done_at"]:
            closed.setdefault(it["done_at"]["sha"], []).append(it["name"])
    tl = ""
    for c in reversed(log):
        names = closed.get(c["sha"], [])
        tag = f'<span class="closes">closes {len(names)}</span>' if names else ""
        tl += (f'<li><span class="tsha">{c["short"]}</span><span class="tdate">{c["date"].strftime("%b %d %H:%M")}</span>'
               f'<span class="tsub">{esc(c["subject"])}</span>{tag}</li>')

    # code by area
    amax = max([v for _, v in areas] + [1])
    bars = "".join(
        f'<div class="brow" data-tip="{esc(k)}: {v:,} lines"><span class="bk">{esc(k)}</span>'
        f'<span class="btrack"><span class="bfill" style="width:{100 * v / amax:.1f}%"></span></span>'
        f'<span class="bv">{v:,}</span></div>' for k, v in areas)

    # in flight
    inflight_items = [it for it in items if it["state"] == "in_progress"]
    flight = ""
    if dirty:
        groups: dict[str, list[str]] = {}
        for code, path in dirty:
            parent = str(Path(path).parent)
            groups.setdefault(parent if parent != "." else "(root)", []).append(code)
        rows = ""
        for folder, codes in sorted(groups.items()):
            kind = "new" if all(c == "??" for c in codes) else "changed"
            rows += (f'<li><span class="fname">{esc(folder)}/</span>'
                     f'<span class="fcode">{len(codes)} {kind}</span></li>')
        flight = f'<ul class="flist">{rows}</ul>'
    else:
        flight = '<p class="muted">Working tree is clean.</p>'
    next_up = [it for it in items if it["state"] in ("in_progress", "planned")][:5]
    next_html = "".join(f'<li><span class="cell s-{it["state"]}"></span>{esc(it["name"])}</li>' for it in next_up)

    head_txt = f'{branch} @ {head["short"]}' if head else branch
    return TEMPLATE.format(
        title=esc(roadmap.get("title", "Roadmap")), vision=esc(roadmap.get("vision", "")),
        head=esc(head_txt), updated=now.strftime("%b %d, %H:%M:%S"), sig=sig,
        pct=pct, done=counts["done"], total=len(counted), waffle=waffle, legend=legend,
        stats=stat_html, phase_rows=phase_rows, phase_detail=phase_detail, charts=charts,
        timeline=tl, bars=bars, flight=flight, next=next_html,
        inflight_n=len(inflight_items), dirty_n=len(dirty),
    )


TEMPLATE = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<style>
:root{{--bg:#fff;--fg:#0a0a0a;--mute:#6b6b6b;--faint:#a3a3a3;--line:#e5e5e5;--soft:#f4f4f4;--hatch:#0a0a0a}}
@media (prefers-color-scheme:dark){{:root:not([data-theme="light"]){{--bg:#0a0a0a;--fg:#f5f5f5;--mute:#9a9a9a;--faint:#5c5c5c;--line:#262626;--soft:#151515;--hatch:#f5f5f5}}}}
:root[data-theme="dark"]{{--bg:#0a0a0a;--fg:#f5f5f5;--mute:#9a9a9a;--faint:#5c5c5c;--line:#262626;--soft:#151515;--hatch:#f5f5f5}}
*{{box-sizing:border-box;margin:0;padding:0}}
body{{background:var(--bg);color:var(--fg);font:15px/1.5 ui-sans-serif,-apple-system,"SF Pro Text","Helvetica Neue",Helvetica,Arial,sans-serif;-webkit-font-smoothing:antialiased}}
.mono,.eyebrow,.iev,.tsha,.tdate,.bv,.pcount,.axis,.fcode,.meta{{font-family:ui-monospace,"SF Mono",Menlo,monospace}}
main{{max-width:880px;margin:0 auto;padding:56px 16px 96px}}
.eyebrow{{font-size:11px;letter-spacing:.12em;text-transform:uppercase;color:var(--mute)}}
h1{{font-size:30px;line-height:1.15;font-weight:600;letter-spacing:-.02em;margin:10px 0 10px}}
.vision{{color:var(--mute);max-width:60ch}}
.meta{{font-size:12px;color:var(--mute);margin-top:14px;display:flex;gap:14px;flex-wrap:wrap;align-items:center}}
.live{{display:inline-flex;align-items:center;gap:6px}}
.live i{{width:6px;height:6px;border-radius:50%;background:var(--fg);animation:pulse 2s ease-in-out infinite}}
@keyframes pulse{{50%{{opacity:.2}}}}
@media (prefers-reduced-motion:reduce){{.live i{{animation:none}}}}
section.block{{margin-top:56px}}
h2{{font-size:12px;font-weight:500;letter-spacing:.12em;text-transform:uppercase;color:var(--mute);padding-bottom:10px;border-bottom:1px solid var(--line);margin-bottom:20px;display:flex;justify-content:space-between}}
.hero{{display:grid;grid-template-columns:auto 1fr;gap:40px;align-items:end;margin-top:44px;padding:28px 0;border-top:1px solid var(--fg);border-bottom:1px solid var(--line)}}
.pct{{font-size:112px;line-height:.85;font-weight:600;letter-spacing:-.05em;font-variant-numeric:tabular-nums}}
.pct sup{{font-size:36px;letter-spacing:0;vertical-align:top;margin-left:4px;font-weight:500}}
.pctcap{{font-size:13px;color:var(--mute);margin-top:12px}}
.waffle{{display:flex;flex-wrap:wrap;gap:10px}}
.wgroup{{display:flex;flex-wrap:wrap;gap:3px}}
.cell{{display:inline-block;width:18px;height:18px;border:1.5px solid var(--fg);border-radius:3px;flex:none}}
.s-done{{background:var(--fg)}}
.s-in_progress{{background:repeating-linear-gradient(135deg,var(--hatch) 0 1.5px,transparent 1.5px 4.5px)}}
.s-planned{{background:transparent}}
.s-dropped{{border-style:dashed;border-color:var(--faint);background:linear-gradient(to top right,transparent calc(50% - .75px),var(--faint) calc(50% - .75px),var(--faint) calc(50% + .75px),transparent calc(50% + .75px))}}
.legend{{display:flex;gap:18px;flex-wrap:wrap;margin-top:16px;font-size:13px;color:var(--mute)}}
.lg{{display:inline-flex;align-items:center;gap:7px}}.lg .cell{{width:12px;height:12px;border-radius:2px}}.lg b{{color:var(--fg);font-weight:600}}
.stats{{display:grid;grid-template-columns:repeat(5,1fr);border-bottom:1px solid var(--line)}}
.stat{{padding:18px 0 18px 16px;border-left:1px solid var(--line)}}.stat:first-child{{border-left:0;padding-left:0}}
.sv{{font-size:26px;font-weight:600;letter-spacing:-.02em;font-variant-numeric:tabular-nums}}.sk{{font-size:12px;color:var(--mute)}}
.prow{{display:grid;grid-template-columns:220px 1fr 48px;gap:16px;align-items:center;padding:9px 0;color:inherit;text-decoration:none;border-bottom:1px solid var(--line)}}
.prow:hover .pname{{text-decoration:underline;text-underline-offset:3px}}
.pname{{font-size:14px}}.pcount{{font-size:12px;text-align:right;color:var(--mute)}}
.pbar{{display:flex;gap:2px;height:14px}}
.seg{{flex:1;border:1.5px solid var(--fg);border-radius:2px}}.seg.s-dropped{{flex:.5;background:none;border-color:var(--faint)}}
.phases{{display:grid;grid-template-columns:1fr 1fr;gap:28px 40px;margin-top:36px}}
.phase h3{{font-size:15px;font-weight:600;display:flex;justify-content:space-between;align-items:baseline;padding-bottom:8px;border-bottom:1px solid var(--fg)}}
.phase h3 span{{font:12px ui-monospace,"SF Mono",Menlo,monospace;color:var(--mute)}}
.pnote{{font-size:12.5px;color:var(--mute);margin-top:8px}}
.items{{list-style:none}}
.item{{display:grid;grid-template-columns:14px 1fr auto;gap:10px;align-items:start;padding:9px 0;border-bottom:1px solid var(--line)}}
.item .cell{{width:12px;height:12px;border-radius:2px;margin-top:4px}}
.ibody{{min-width:0}}.files li{{word-break:break-all}}
.iname{{display:block;font-size:14px}}.idetail{{display:block;font-size:12.5px;color:var(--mute)}}
.st-dropped .iname{{color:var(--faint);text-decoration:line-through}}.st-planned .iname{{color:var(--mute)}}
.iev{{font-size:11.5px;color:var(--mute);white-space:nowrap;padding-top:2px}}
.st-done .iev{{color:var(--fg)}}
.files{{list-style:none;margin-top:4px;font:11.5px ui-monospace,"SF Mono",Menlo,monospace;color:var(--mute)}}
.charts{{display:grid;grid-template-columns:1fr 1fr;gap:32px}}
.chart figcaption{{font-size:13px;margin-bottom:8px}}
.chart svg{{width:100%;height:auto;display:block;overflow:visible}}
.grid{{stroke:var(--line);stroke-width:1}}.baseline{{stroke:var(--fg);stroke-width:1}}
.axis{{font-size:10px;fill:var(--mute)}}.endlabel{{font:600 13px ui-sans-serif,-apple-system,sans-serif;fill:var(--fg)}}
.line{{fill:none;stroke:var(--fg);stroke-width:2;stroke-linejoin:round}}.area{{fill:var(--soft)}}
.dot{{fill:var(--fg);stroke:var(--bg);stroke-width:2}}.dot.hollow{{fill:var(--bg);stroke:var(--fg);stroke-width:2}}
.hit:hover .dot{{r:6}}
.timeline{{list-style:none;margin-top:28px}}
.timeline li{{display:grid;grid-template-columns:64px 96px 1fr auto;gap:12px;padding:8px 0;border-bottom:1px solid var(--line);font-size:13.5px;align-items:baseline}}
.tsha{{font-size:12px}}.tdate{{font-size:12px;color:var(--mute)}}
.closes{{font-size:11px;border:1px solid var(--fg);border-radius:99px;padding:0 8px;white-space:nowrap}}
.brow{{display:grid;grid-template-columns:150px 1fr 64px;gap:14px;align-items:center;padding:5px 0;font-size:13px}}
.bk{{font-family:ui-monospace,"SF Mono",Menlo,monospace;font-size:12px}}
.btrack{{height:10px}}.bfill{{display:block;height:100%;background:var(--fg);border-radius:0 3px 3px 0;min-width:2px}}
.bv{{font-size:12px;text-align:right;color:var(--mute)}}
.split{{display:grid;grid-template-columns:1fr 1fr;gap:40px}}
.split h4{{font-size:13px;font-weight:600;margin-bottom:10px}}
.nextl{{list-style:none}}.nextl li{{display:flex;gap:10px;align-items:center;padding:7px 0;border-bottom:1px solid var(--line);font-size:14px}}
.nextl .cell{{width:12px;height:12px;border-radius:2px}}
.flist{{list-style:none;font:12px ui-monospace,"SF Mono",Menlo,monospace}}.flist li{{padding:5px 0;border-bottom:1px solid var(--line)}}.fname{{word-break:break-all}}
.flist li{{display:flex;justify-content:space-between;gap:12px}}.fcode{{color:var(--mute);white-space:nowrap}}
.muted{{color:var(--mute);font-size:13px}}
footer{{margin-top:64px;padding-top:16px;border-top:1px solid var(--line);font-size:12.5px;color:var(--mute)}}
footer code{{font:12px ui-monospace,"SF Mono",Menlo,monospace;color:var(--fg)}}
#tip{{position:fixed;pointer-events:none;background:var(--fg);color:var(--bg);font-size:12px;padding:5px 8px;border-radius:4px;opacity:0;transition:opacity .12s;z-index:9;max-width:280px}}
[data-tip]{{cursor:default}}
@media (max-width:720px){{
  .hero{{grid-template-columns:1fr;gap:24px}}.pct{{font-size:84px}}
  .stats{{grid-template-columns:repeat(2,1fr)}}.stat{{border-left:0;padding-left:0;border-top:1px solid var(--line)}}
  .phases,.charts,.split{{grid-template-columns:1fr}}
  .prow{{grid-template-columns:1fr 40px}}.pbar{{grid-column:1/-1;grid-row:2}}
  .timeline li{{grid-template-columns:60px 1fr}}.tdate,.closes{{display:none}}
  .brow{{grid-template-columns:110px 1fr 52px}}
  .item{{grid-template-columns:14px 1fr}}.iev{{grid-column:2;padding-top:0}}
}}
</style></head>
<body><main>
<div class="eyebrow">Engram · progress</div>
<h1>How much of the roadmap is built</h1>
<p class="vision">{vision}</p>
<div class="meta"><span>{head}</span><span>updated {updated}</span><span class="live"><i></i>rebuilds on commit and on file changes</span></div>

<div class="hero">
  <div><div class="pct">{pct}<sup>%</sup></div><div class="pctcap">{done} of {total} items done. In-progress items count as half.</div></div>
  <div><div class="waffle">{waffle}</div><div class="legend">{legend}</div></div>
</div>
<div class="stats">{stats}</div>

<section class="block"><h2>By phase</h2>{phase_rows}
<div class="phases">{phase_detail}</div></section>

<section class="block"><h2>Momentum</h2><div class="charts">{charts}</div>
<ul class="timeline">{timeline}</ul></section>

<section class="block"><h2>In flight<span>{inflight_n} items · {dirty_n} uncommitted files</span></h2>
<div class="split"><div><h4>Next up</h4><ul class="nextl">{next}</ul></div><div><h4>Working tree</h4>{flight}</div></div></section>

<section class="block"><h2>Code by area<span>lines</span></h2>{bars}</section>

<footer>Built by <code>scripts/progress.py</code> from <code>docs/progress/roadmap.json</code> and git. Edit the JSON to change the roadmap. Status rules are at the top of that file.</footer>
</main>
<div id="tip" role="tooltip"></div>
<script>
(function(){{
  var tip=document.getElementById('tip');
  document.addEventListener('mouseover',function(e){{var t=e.target.closest('[data-tip]');if(!t){{tip.style.opacity=0;return}}tip.textContent=t.getAttribute('data-tip');tip.style.opacity=1}});
  document.addEventListener('mousemove',function(e){{var x=Math.min(e.clientX+12,innerWidth-tip.offsetWidth-8);tip.style.left=x+'px';tip.style.top=(e.clientY+14)+'px'}});
  var SIG='{sig}';
  window.__engramStamp=function(s){{if(s&&s!==SIG)location.reload()}};
  function poll(){{var s=document.createElement('script');s.src='stamp.js?'+Date.now();s.onload=s.onerror=function(){{s.remove()}};document.head.appendChild(s)}}
  if(location.protocol==='file:'||location.protocol.indexOf('http')===0)setInterval(poll,4000);
}})();
</script>
</body></html>
"""


# ---------- commands ----------

EMBED_CSS = "<style>html,body{background:transparent!important}main{padding:8px 0 24px!important;max-width:none!important}.live{display:none!important}</style>"


def snapshot(roadmap: dict, log: list[dict], dirty: list[tuple[str, str]]) -> dict:
    items = [it for ph in roadmap["phases"] for it in ph["items"]]
    counted = [it for it in items if it["state"] != "dropped"]
    return {
        "headSha": log[-1]["short"] if log else None,
        "branch": git("rev-parse", "--abbrev-ref", "HEAD").strip(),
        "overallPercent": round(100 * sum(WEIGHT[it["state"]] for it in counted) / max(len(counted), 1)),
        "counts": {k: sum(1 for it in items if it["state"] == k) for k in LABEL},
        "tests": test_count(None),
        "uncommittedFiles": len(dirty),
        "phases": {ph["name"]: {it["name"]: it["state"] for it in ph["items"]} for ph in roadmap["phases"]},
    }


def write_atomic(path: Path, text: str) -> None:
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(text)
    tmp.replace(path)


def build() -> str:
    roadmap = json.loads(ROADMAP.read_text())
    log, dirty = commits(), dirty_paths()
    resolve(roadmap, log, dirty)
    sig = signature()
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    page = render(roadmap, log, dirty, sig)
    write_atomic(PAGE, page)
    # embed.html is for html_render inside T3 threads: no page background, no reload polling
    embed = page.replace("</head>", EMBED_CSS + "</head>", 1)
    embed = embed[: embed.index("<script>")] + "</body></html>\n"
    write_atomic(OUT_DIR / "embed.html", embed)
    write_atomic(OUT_DIR / "data.json", json.dumps(snapshot(roadmap, log, dirty), indent=2) + "\n")
    STAMP.write_text(f'window.__engramStamp&&window.__engramStamp("{sig}");\n')
    return sig


def watch(interval: float = 3.0) -> None:
    last = None
    me = Path(__file__).resolve()
    born = me.stat().st_mtime
    while True:
        try:
            if me.stat().st_mtime != born:  # pick up edits to this script
                os.execv(sys.executable, [sys.executable, str(me), "--watch"])
            sig = signature()
            if sig != last:
                build()
                last = sig
        except Exception as exc:  # keep the watcher alive across transient git states
            print(f"progress: {exc}", file=sys.stderr)
        time.sleep(interval)


def hooks_dir() -> Path:
    rel = git("rev-parse", "--git-path", "hooks").strip()
    return (ROOT / rel).resolve()


def install_hooks() -> None:
    line = f'{HOOK_MARK}\n(cd "$(git rev-parse --show-toplevel)" && python3 scripts/progress.py >/dev/null 2>&1 &)\n'
    d = hooks_dir()
    d.mkdir(parents=True, exist_ok=True)
    for name in HOOKS:
        hook = d / name
        text = hook.read_text() if hook.exists() else "#!/bin/sh\n"
        if HOOK_MARK not in text:
            hook.write_text(text.rstrip("\n") + "\n" + line)
        hook.chmod(0o755)
    print(f"hooks installed in {d}")


def install_agent() -> None:
    py = sys.executable or "/usr/bin/python3"
    AGENT_PLIST.parent.mkdir(parents=True, exist_ok=True)
    AGENT_PLIST.write_text(f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{AGENT_LABEL}</string>
<key>ProgramArguments</key><array><string>{py}</string><string>{Path(__file__).resolve()}</string><string>--watch</string></array>
<key>WorkingDirectory</key><string>{ROOT}</string>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>LowPriorityIO</key><true/><key>ProcessType</key><string>Background</string>
<key>StandardErrorPath</key><string>/tmp/{AGENT_LABEL}.log</string>
</dict></plist>
""")
    uid = os.getuid()
    subprocess.run(["launchctl", "bootout", f"gui/{uid}/{AGENT_LABEL}"], capture_output=True)
    subprocess.run(["launchctl", "bootstrap", f"gui/{uid}", str(AGENT_PLIST)], check=False)
    print(f"launchd agent {AGENT_LABEL} running")


def uninstall() -> None:
    d = hooks_dir()
    for name in HOOKS:
        hook = d / name
        if hook.exists() and HOOK_MARK in hook.read_text():
            kept = hook.read_text().split(HOOK_MARK)[0].rstrip("\n")
            if kept.strip() in ("", "#!/bin/sh"):
                hook.unlink()
            else:
                hook.write_text(kept + "\n")
    subprocess.run(["launchctl", "bootout", f"gui/{os.getuid()}/{AGENT_LABEL}"], capture_output=True)
    AGENT_PLIST.unlink(missing_ok=True)
    print("hooks and agent removed")


if __name__ == "__main__":
    arg = sys.argv[1] if len(sys.argv) > 1 else ""
    if arg == "--watch":
        watch()
    elif arg == "--install":
        install_hooks(); build()
    elif arg == "--install-agent":
        install_hooks(); install_agent()
    elif arg == "--uninstall":
        uninstall()
    else:
        build()
        print(PAGE)
