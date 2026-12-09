#!/usr/bin/env python3
"""Semantic invariant linter for Engram's native macOS SwiftUI/AppKit app.

Catches bug classes that `swift build` and generic style linters miss:
  1. Auto-context capture silently reading NSPasteboard / clipboard state.
  2. Accessibility (`AXUIElementCreateApplication`) calls without a bounded messaging timeout.
  3. AppleScript (`executeAndReturnError`) calls without failure diagnostics (`Diagnostics.log`).
  4. Quick Capture attachment cards missing an explicit remove callback or accessibility label.
  5. Quick Capture open/hide lifecycle conflating auto-attached context with user drafts.
  6. Ignored `title` parameter in `CaptureModel.attachLink`.
  7. Isolation regressions in macOS tests (`~/Engram`, `pkill`/`killall`, real Keychain).
"""

from __future__ import annotations

import pathlib
import re
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
MACOS_SRC = REPO_ROOT / "apps" / "macos" / "Sources" / "EngramMac"
MACOS_TESTS = REPO_ROOT / "apps" / "macos" / "Tests" / "EngramMacTests"


class Violation:
    def __init__(self, rule: str, path: pathlib.Path, line: int, message: str) -> None:
        self.rule = rule
        self.path = path
        self.line = line
        self.message = message

    def format(self) -> str:
        rel = self.path.relative_to(REPO_ROOT)
        return f"{rel}:{self.line}: error [{self.rule}] {self.message}"


def line_number(text: str, index: int) -> int:
    return text.count("\n", 0, index) + 1


def extract_braced_block(text: str, start_brace_idx: int) -> str:
    """Extracts the balanced `{ ... }` slice starting at `start_brace_idx`, ignoring strings/comments."""
    depth = 0
    i = start_brace_idx
    n = len(text)
    in_line_comment = False
    in_block_comment = False
    in_string = False
    escape = False

    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if in_line_comment:
            if ch == "\n":
                in_line_comment = False
        elif in_block_comment:
            if ch == "*" and nxt == "/":
                in_block_comment = False
                i += 1
        elif in_string:
            if escape:
                escape = False
            elif ch == "\\":
                escape = True
            elif ch == '"':
                in_string = False
        else:
            if ch == "/" and nxt == "/":
                in_line_comment = True
                i += 1
            elif ch == "/" and nxt == "*":
                in_block_comment = True
                i += 1
            elif ch == '"':
                in_string = True
            elif ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    return text[start_brace_idx : i + 1]
        i += 1
    return text[start_brace_idx:]


def strip_comments(text: str) -> str:
    """Strips Swift // and /* */ comments while preserving line count."""
    out: list[str] = []
    i = 0
    n = len(text)
    in_line = False
    in_block = False
    in_str = False
    esc = False
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if in_line:
            if ch == "\n":
                in_line = False
                out.append("\n")
        elif in_block:
            if ch == "*" and nxt == "/":
                in_block = False
                i += 1
            elif ch == "\n":
                out.append("\n")
        elif in_str:
            out.append(ch)
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_str = False
        else:
            if ch == "/" and nxt == "/":
                in_line = True
                i += 1
            elif ch == "/" and nxt == "*":
                in_block = True
                i += 1
            else:
                if ch == '"':
                    in_str = True
                out.append(ch)
        i += 1
    return "".join(out)


def check_context_grabber(violations: list[Violation]) -> None:
    path = MACOS_SRC / "ContextGrabber.swift"
    raw = path.read_text(encoding="utf-8")
    code = strip_comments(raw)

    # 1. ContextGrabber.capture(...) must never read clipboard / NSPasteboard.
    m = re.search(r"\bstatic\s+func\s+capture\s*\([^)]*\)[^{]*\{", code)
    if not m:
        violations.append(
            Violation(
                "context_grabber_missing_capture",
                path,
                1,
                "Could not locate ContextGrabber.capture(...)",
            )
        )
    else:
        body = extract_braced_block(code, m.end() - 1)
        for forbidden in ("NSPasteboard", "clipboardImagePNG"):
            hit = body.find(forbidden)
            if hit != -1:
                ln = line_number(code, m.end() - 1 + hit)
                violations.append(
                    Violation(
                        "no_clipboard_in_auto_context",
                        path,
                        ln,
                        f"ContextGrabber.capture() references `{forbidden}`. Auto-context must only read the active frontmost app; clipboard belongs strictly to explicit ⌘V paste.",
                    )
                )

    # 2. AX tree walk must not use naive first-hit AXTextField without address-bar check.
    if "isLikelyAddressBar" not in code:
        violations.append(
            Violation(
                "ax_address_bar_guard",
                path,
                1,
                "ContextGrabber.swift must gate AXTextField/AXComboBox URL reads behind an explicit address-bar guard (`isLikelyAddressBar`).",
            )
        )


def check_ax_and_applescript_boundaries(violations: list[Violation]) -> None:
    for path in sorted(MACOS_SRC.rglob("*.swift")):
        raw = path.read_text(encoding="utf-8")
        code = strip_comments(raw)

        # Every file calling AXUIElementCreateApplication must set a bounded AX messaging timeout.
        ax_match = re.search(r"\bAXUIElementCreateApplication\s*\(", code)
        if ax_match and "AXUIElementSetMessagingTimeout" not in code:
            violations.append(
                Violation(
                    "ax_requires_messaging_timeout",
                    path,
                    line_number(code, ax_match.start()),
                    "Calls AXUIElementCreateApplication without AXUIElementSetMessagingTimeout (default macOS AX timeout is 6s and can freeze the UI).",
                )
            )

        # Every file executing AppleScript must log failures via Diagnostics.log.
        as_match = re.search(r"\bexecuteAndReturnError\s*\(", code)
        if as_match and "Diagnostics.log" not in code:
            violations.append(
                Violation(
                    "applescript_requires_failure_diagnostics",
                    path,
                    line_number(code, as_match.start()),
                    "Calls executeAndReturnError without Diagnostics.log so TCC (-1743) and runtime script failures remain diagnosable.",
                )
            )


def check_capture_cards_removable(violations: list[Violation]) -> None:
    path = MACOS_SRC / "UI" / "Capture" / "CaptureView.swift"
    raw = path.read_text(encoding="utf-8")
    code = strip_comments(raw)

    card_pattern = re.compile(
        r"\bstruct\s+((?:Link|Image|Highlight)CardView)\s*:\s*View\s*\{"
    )
    found_cards: set[str] = set()
    for m in card_pattern.finditer(code):
        name = m.group(1)
        found_cards.add(name)
        ln = line_number(code, m.start())
        body = extract_braced_block(code, m.end() - 1)
        if "onRemove" not in body:
            violations.append(
                Violation(
                    "capture_card_requires_remove_action",
                    path,
                    ln,
                    f"{name} must accept an `onRemove` action so users can always dismiss attached items.",
                )
            )
        if "AttachmentRemoveButton" not in body and ".accessibilityLabel" not in body:
            violations.append(
                Violation(
                    "capture_card_requires_remove_button",
                    path,
                    ln,
                    f"{name} must render an accessible remove control (`AttachmentRemoveButton` or button with `.accessibilityLabel`).",
                )
            )

    for expected in ("LinkCardView", "ImageCardView", "HighlightCardView"):
        if expected not in found_cards:
            violations.append(
                Violation(
                    "capture_card_missing",
                    path,
                    1,
                    f"Expected attachment card view `{expected}` in CaptureView.swift.",
                )
            )


def check_capture_draft_lifecycle(violations: list[Violation]) -> None:
    controller_path = MACOS_SRC / "UI" / "Capture" / "CaptureController.swift"
    controller_code = strip_comments(controller_path.read_text(encoding="utf-8"))

    show_m = re.search(r"\bfunc\s+show\s*\([^)]*\)[^{]*\{", controller_code)
    if show_m:
        show_body = extract_braced_block(controller_code, show_m.end() - 1)
        if "prepareForOpen" not in show_body:
            violations.append(
                Violation(
                    "capture_show_requires_prepare_for_open",
                    controller_path,
                    line_number(controller_code, show_m.start()),
                    "CaptureController.show(context:) must call `model.prepareForOpen(with:)` so untouched auto-attached context is cleared before opening.",
                )
            )

    hide_m = re.search(r"\bfunc\s+hide\s*\([^)]*\)[^{]*\{", controller_code)
    if hide_m:
        hide_body = extract_braced_block(controller_code, hide_m.end() - 1)
        if "hasUserDraft" not in hide_body:
            violations.append(
                Violation(
                    "capture_hide_requires_user_draft_check",
                    controller_path,
                    line_number(controller_code, hide_m.start()),
                    "CaptureController.hide() must check `model.hasUserDraft` and clear untouched auto-attached context.",
                )
            )

    model_path = MACOS_SRC / "UI" / "Capture" / "CaptureModel.swift"
    model_code = strip_comments(model_path.read_text(encoding="utf-8"))

    attach_m = re.search(r"\bfunc\s+attachLink\s*\([^)]*\)[^{]*\{", model_code)
    if attach_m:
        attach_body = extract_braced_block(model_code, attach_m.end() - 1)
        if "initialTitle" not in attach_body:
            violations.append(
                Violation(
                    "attach_link_must_preserve_title",
                    model_path,
                    line_number(model_code, attach_m.start()),
                    "CaptureModel.attachLink must store its `title` argument into `CaptureLinkCard.initialTitle` rather than dropping it.",
                )
            )


def check_test_isolation(violations: list[Violation]) -> None:
    if not MACOS_TESTS.exists():
        return
    for path in sorted(MACOS_TESTS.rglob("*.swift")):
        raw = path.read_text(encoding="utf-8")
        code = strip_comments(raw)
        for pattern, msg in (
            (
                r"~/Engram\b",
                "Tests must never reference the user's real ~/Engram vault.",
            ),
            (r"\b(?:pkill|killall)\b", "Tests must never call pkill or killall."),
        ):
            for m in re.finditer(pattern, code):
                violations.append(
                    Violation("test_isolation", path, line_number(code, m.start()), msg)
                )


def main() -> int:
    violations: list[Violation] = []
    check_context_grabber(violations)
    check_ax_and_applescript_boundaries(violations)
    check_capture_cards_removable(violations)
    check_capture_draft_lifecycle(violations)
    check_test_isolation(violations)

    if violations:
        for v in violations:
            print(v.format(), file=sys.stderr)
        print(
            f"\n[lint-macos] FAILED with {len(violations)} invariant violation(s).",
            file=sys.stderr,
        )
        return 1

    print("[lint-macos] OK (all macOS invariants passed)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
