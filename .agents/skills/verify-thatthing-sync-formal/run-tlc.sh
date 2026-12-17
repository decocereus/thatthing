#!/usr/bin/env bash
# Model-check That Thing's sync protocol (tla/ThatThingSync.tla) with TLC.
#
#   run-tlc.sh                  run every tla/*.cfg
#   run-tlc.sh sqlite_occ f1_cursor_skip   run the named configs only
#
# Each .cfg starts with "\* Expected: PASS" or "\* Expected: <Invariant> ...".
# The script exits 0 only when every config gives its expected result.
# Full TLC output (with counterexample traces) is kept in $TLC_OUT
# (default: a fresh temp dir, printed at the end).
#
# Tool versions are pinned and SHA-256 checked:
#   tla2tools.jar v1.7.4 (TLC 2.19)
#   Java: $THATTHING_TLC_JAVA, else a working `java` on PATH, else
#         Temurin JRE 21.0.9+10 (macOS arm64 only) downloaded into the cache.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SPEC_DIR="$HERE/tla"
CACHE="${THATTHING_FORMAL_CACHE:-$HOME/.cache/thatthing-formal}"

TLA_JAR="$CACHE/tla2tools-1.7.4.jar"
TLA_URL="https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar"
TLA_SHA="936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"

JRE_TGZ="$CACHE/OpenJDK21U-jre_aarch64_mac_hotspot_21.0.9_10.tar.gz"
JRE_URL="https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.9%2B10/OpenJDK21U-jre_aarch64_mac_hotspot_21.0.9_10.tar.gz"
JRE_SHA="1f7f6506b598e85d7d8ff8b36563d98657d2d81b16bfca3cd242d7906cfbd11b"
JRE_JAVA="$CACHE/jre-21.0.9_10/jdk-21.0.9+10-jre/Contents/Home/bin/java"

sha_ok() { [ -f "$1" ] && [ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ]; }

fetch() { # path url sha
    if sha_ok "$1" "$3"; then return; fi
    mkdir -p "$CACHE"
    echo "downloading $(basename "$1") ..." >&2
    curl -fsSL -o "$1.part" "$2"
    mv "$1.part" "$1"
    sha_ok "$1" "$3" || {
        echo "SHA-256 mismatch for $1" >&2
        rm -f "$1"; exit 2
    }
}

pick_java() {
    if [ -n "${THATTHING_TLC_JAVA:-}" ]; then
        echo "$THATTHING_TLC_JAVA"; return
    fi
    if command -v java >/dev/null 2>&1 && java -version >/dev/null 2>&1; then
        echo java; return
    fi
    if [ -x "$JRE_JAVA" ]; then
        echo "$JRE_JAVA"; return
    fi
    if [ "$(uname -s)-$(uname -m)" != "Darwin-arm64" ]; then
        echo "No Java found. Install Java 11+ or set THATTHING_TLC_JAVA." >&2; exit 2
    fi
    fetch "$JRE_TGZ" "$JRE_URL" "$JRE_SHA"
    mkdir -p "$CACHE/jre-21.0.9_10"
    tar -xzf "$JRE_TGZ" -C "$CACHE/jre-21.0.9_10"
    echo "$JRE_JAVA"
}

fetch "$TLA_JAR" "$TLA_URL" "$TLA_SHA"
JAVA="$(pick_java)"

OUT="${TLC_OUT:-$(mktemp -d "${TMPDIR:-/tmp}/thatthing-tlc.XXXXXX")}"
mkdir -p "$OUT"

if [ $# -gt 0 ]; then
    CFGS=()
    for n in "$@"; do CFGS+=("$SPEC_DIR/${n%.cfg}.cfg"); done
else
    CFGS=("$SPEC_DIR"/*.cfg)
fi

status=0
printf '%-30s %-22s %-22s %6s  %s\n' CONFIG EXPECTED GOT TIME RESULT
for cfg in "${CFGS[@]}"; do
    name="$(basename "$cfg" .cfg)"
    [ -f "$cfg" ] || {
        echo "no such config: $cfg" >&2
        status=1; continue
    }
    expected="$(head -1 "$cfg" | sed -E 's/^\\\* Expected: ([A-Za-z]+).*/\1/')"
    log="$OUT/$name.log"
    start=$(date +%s)
    (cd "$SPEC_DIR" && "$JAVA" -XX:+UseParallelGC -cp "$TLA_JAR" tlc2.TLC \
        -workers auto -cleanup -metadir "$OUT/$name.states" \
        -config "$name.cfg" ThatThingSync.tla) >"$log" 2>&1 || true
    secs=$(($(date +%s) - start))
    rm -rf "$OUT/$name.states"
    if grep -q "Model checking completed. No error has been found." "$log"; then
        got=PASS
    elif got="$(grep -oE '(Invariant|Action property|Temporal properties?) [A-Za-z]* ?(is|were) violated' "$log" | head -1)" && [ -n "$got" ]; then
        got="$(echo "$got" | sed -E 's/^(Invariant|Action property) ([A-Za-z]+) is violated/\2/; s/^Temporal.*/TemporalViolation/')"
    else
        got=ERROR
    fi
    if [ "$got" = "$expected" ]; then verdict=ok; else
        verdict="UNEXPECTED"
        status=1
    fi
    printf '%-30s %-22s %-22s %5ss  %s\n' "$name" "$expected" "$got" "$secs" "$verdict"
done
echo "TLC logs and counterexample traces: $OUT"
exit $status
