#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
RUFF_VERSION="0.15.7"
SHELL_SCRIPTS=(
    "$ROOT_DIR"/scripts/*.sh
    "$ROOT_DIR"/scripts/pre-push
    "$ROOT_DIR"/.agents/skills/verify-thatthing/scripts/*.sh
    "$ROOT_DIR"/.agents/skills/verify-thatthing-sync-formal/run-tlc.sh
)
PYTHON_PATHS=("$ROOT_DIR/scripts" "$ROOT_DIR/evals")

require() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "[$1] missing; install it with: $2" >&2
        exit 127
    fi
}

run_ruff() {
    if command -v ruff >/dev/null 2>&1 && [[ "$(ruff --version)" == "ruff $RUFF_VERSION" ]]; then
        ruff "$@"
    else
        require uvx "brew install uv"
        uvx "ruff@$RUFF_VERSION" "$@"
    fi
}

run_macos() {
    echo "==> [macos] SwiftLint (correctness + That Thing custom rules)"
    require swiftlint "brew install swiftlint"
    swiftlint lint \
        --config "$ROOT_DIR/apps/macos/.swiftlint.yml" \
        --strict \
        --quiet \
        "$ROOT_DIR/apps/macos/Sources" \
        "$ROOT_DIR/apps/macos/Tests"
    echo "[swiftlint] OK"

    echo "==> [macos] That Thing semantic invariants (scripts/lint-macos.py)"
    python3 "$ROOT_DIR/scripts/lint-macos.py"

    echo "==> [macos] Swift unit & headless UI tests"
    (cd "$ROOT_DIR/apps/macos" && xcrun swift test)
    echo "==> [macos] Shared iPhone capture and folder handoff tests"
    xcrun swift test --package-path "$ROOT_DIR/apps/ios/ThatThingCaptureKit"
}

run_rust() {
    echo "==> [rust] cargo test --workspace --all-targets"
    (cd "$ROOT_DIR" && THATTHING_KEYCHAIN_BACKEND=none cargo test --workspace --all-targets --locked)
}

lint_rust() {
    echo "==> [lint-rust] rustfmt + clippy"
    (cd "$ROOT_DIR" && cargo fmt --all --check)
    (cd "$ROOT_DIR" && THATTHING_KEYCHAIN_BACKEND=none cargo clippy --workspace --all-targets --locked -- -D warnings)
}

lint_swift() {
    echo "==> [lint-swift] swift-format"
    (cd "$ROOT_DIR/apps/macos" && xcrun swift-format lint --strict --recursive --parallel Sources Tests Package.swift)
}

lint_web() {
    echo "==> [lint-web] prettier + astro check"
    require pnpm "brew install pnpm"
    pnpm --dir "$ROOT_DIR/apps/web" exec prettier --check .
    pnpm --dir "$ROOT_DIR/apps/web" exec astro check
}

lint_scripts() {
    echo "==> [lint-scripts] ruff + shellcheck + shfmt + actionlint"
    run_ruff format --check "${PYTHON_PATHS[@]}"
    run_ruff check "${PYTHON_PATHS[@]}"
    require shellcheck "brew install shellcheck"
    require shfmt "brew install shfmt"
    shellcheck "${SHELL_SCRIPTS[@]}"
    shfmt --diff "${SHELL_SCRIPTS[@]}"
    require actionlint "brew install actionlint"
    (cd "$ROOT_DIR" && actionlint)
}

lint_all() {
    lint_rust
    lint_swift
    lint_web
    lint_scripts
}

fmt_all() {
    echo "==> [fmt] applying every formatter"
    (cd "$ROOT_DIR" && cargo fmt --all)
    (cd "$ROOT_DIR/apps/macos" && xcrun swift-format format --in-place --recursive --parallel Sources Tests Package.swift)
    pnpm --dir "$ROOT_DIR/apps/web" exec prettier --write .
    run_ruff format "${PYTHON_PATHS[@]}"
    shfmt --write "${SHELL_SCRIPTS[@]}"
}

usage() {
    cat <<'USAGE'
Usage: ./scripts/check.sh [mode...]

  (no mode)       macOS lint, invariants and Swift tests, plus Rust tests if crates/ is dirty
  --macos         macOS SwiftLint, invariants and Swift tests
  --rust          Rust workspace tests
  --lint          every formatter check and linter below
  --lint-rust     rustfmt --check and clippy -D warnings
  --lint-swift    swift-format lint --strict
  --lint-web      prettier --check and astro check
  --lint-scripts  ruff, shellcheck, shfmt and actionlint
  --all           --lint, --macos and --rust
  --fmt           apply every formatter in place
USAGE
}

if [[ $# -eq 0 ]]; then
    run_macos
    if [[ -n "$(git -C "$ROOT_DIR" status --porcelain crates/ Cargo.toml 2>/dev/null)" ]]; then
        echo "==> [auto] Detected Rust changes; also running Rust workspace tests..."
        run_rust
    fi
fi

for mode in "$@"; do
    case "$mode" in
        --macos) run_macos ;;
        --rust) run_rust ;;
        --lint) lint_all ;;
        --lint-rust) lint_rust ;;
        --lint-swift) lint_swift ;;
        --lint-web) lint_web ;;
        --lint-scripts) lint_scripts ;;
        --all)
            lint_all
            run_macos
            run_rust
            ;;
        --fmt)
            fmt_all
            exit 0
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown mode: $mode" >&2
            usage >&2
            exit 2
            ;;
    esac
done

echo "==> All checks PASSED"
