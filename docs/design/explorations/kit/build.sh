#!/bin/bash
# build.sh <page> <out> [idx]
K="$(cd "$(dirname "$0")" && pwd)"
{ cat "$K/head.html" "$K/kit.css" "$K/$1.css"; echo '</style></head><body>'; cat "$K/$1.body.html"; echo '<script>'; cat "$K/kit.js"; echo '</script><script>'; sed "s/__IDX__/${3:-0}/g" "$K/$1.js"; echo '</script></body></html>'; } > "$2"
