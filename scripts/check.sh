#!/usr/bin/env bash
set -euo pipefail

# Unified local verification command for Engram.
# Usage:
#   ./scripts/check.sh            # Run macOS lint + invariants + Swift tests (plus Rust tests if --all or crates/ dirty)
#   ./scripts/check.sh --macos    # macOS SwiftLint + semantic invariants + Swift tests only
#   ./scripts/check.sh --rust     # Rust workspace tests only
#   ./scripts/check.sh --all      # Both macOS and Rust suites

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
MODE="${1:-auto}"

run_macos() {
    echo "==> [macos] SwiftLint (correctness + Engram custom rules)"
    if command -v swiftlint >/dev/null 2>&1; then
        swiftlint lint \
            --config "$ROOT_DIR/apps/macos/.swiftlint.yml" \
            --strict \
            --quiet \
            "$ROOT_DIR/apps/macos/Sources" \
            "$ROOT_DIR/apps/macos/Tests"
        echo "[swiftlint] OK"
    else
        echo "[swiftlint] WARN: swiftlint not installed; install with 'brew install swiftlint' to enforce Swift rules" >&2
    fi

    echo "==> [macos] Engram semantic invariants (scripts/lint-macos.py)"
    python3 "$ROOT_DIR/scripts/lint-macos.py"

    echo "==> [macos] Swift unit & headless UI tests"
    if command -v xcrun >/dev/null 2>&1; then
        (cd "$ROOT_DIR/apps/macos" && xcrun swift test)
    else
        (cd "$ROOT_DIR/apps/macos" && swift test)
    fi
}

run_rust() {
    echo "==> [rust] cargo test --workspace --all-targets"
    (cd "$ROOT_DIR" && ENGRAM_KEYCHAIN_BACKEND=none cargo test --workspace --all-targets)
}

case "$MODE" in
    --macos)
        run_macos
        ;;
    --rust)
        run_rust
        ;;
    --all)
        run_macos
        run_rust
        ;;
    auto)
        run_macos
        if git -C "$ROOT_DIR" status --porcelain crates/ Cargo.toml 2>/dev/null | grep -q .; then
            echo "==> [auto] Detected Rust changes; also running Rust workspace tests..."
            run_rust
        fi
        ;;
    -h|--help)
        sed -n '4,10p' "$0"
        exit 0
        ;;
    *)
        echo "Unknown mode: $MODE (expected --macos | --rust | --all)" >&2
        exit 2
        ;;
esac

echo "==> All checks PASSED"
