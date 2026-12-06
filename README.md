# Engram

**Engram** is a malleable, local-first personal AI OS & Second Brain for multi-harness power users (Claude Code, Codex, OpenCode, Antigravity, T3 Code, and Linux VPSs).

- **Unified Harness Setup:** Inspect skills, rules (`CLAUDE.md`/`AGENTS.md`), MCPs, plugins, and drift across harnesses in one place. Adopt existing custom repos (like `agent-toolkit` or `~/.agents/skills`) in place without breaking symlinks.
- **Intent-Tagged Second Brain:** Save videos, tweets, links, screenshots, and notes in 2 seconds via the global macOS floating hotkey (`⌥⌘E`) with a 1-line intent (*"show me when I ask for video editing inspiration"*). Sorted via **TypeSafe Jev** (with instant offline fallback) and indexed locally in SQLite FTS5.
- **Fast Stdio MCP Server (`engram mcp`):** Exposes `brain_search`, `brain_get`, `brain_list_spaces`, `brain_capture`, and `setup_status` to any AI agent without burning context tokens.
- **Day-1 E2EE Cross-Device Sync:** Plain files on disk encrypted on-device (Argon2id + XChaCha20-Poly1305) and synced across macOS & Linux VPS via **Neon Postgres** (or local SQLite) + **Cloudflare R2** (or local blobs).

## Monorepo Layout

```text
engram/
├── crates/
│   ├── protocol/    # Shared Rust types for vault, captures, MCP, sync, and Mac daemon API
│   ├── crypto/      # Argon2id KDF + XChaCha20-Poly1305 file E2EE + BLAKE3 hashing
│   ├── core/        # Vault config, secret scrubbing, harness adapters, symlink reconciliation
│   ├── index/       # SQLite FTS5 boosted index + Classifier trait (TypeSafe Jev + local)
│   ├── sync/        # E2EE delta sync engine + conflict-copy preservation
│   ├── mcp/         # Fast stdio JSON-RPC 2.0 MCP server
│   ├── server/      # Axum sync server (local SQLite/blobs OR Neon Postgres + Cloudflare R2)
│   └── cli/         # Single static `engram` binary (CLI + MCP + background daemon)
├── apps/
│   └── macos/       # Native SwiftUI + AppKit (`NSPanel` floating bar, menu bar, dashboard)
└── scripts/
    └── build-macos-app.sh
```

## Quick Start

```bash
# Build & test everything
cargo test --workspace

# Read-only audit of your current machine's harnesses, symlinks, and drift
cargo run -p engram-cli -- scan

# Initialize a vault (optionally mounting an existing skills repo non-destructively)
cargo run -p engram-cli -- init --mount ~/Documents/projects/agent-toolkit

# Capture with intent & search
cargo run -p engram-cli -- capture "https://youtube.com/watch?v=demo" \
  --intent "save this video and show me when I ask for video editing inspiration"
cargo run -p engram-cli -- search "video editing inspiration"

# Run the local sync server (uses local SQLite + blobs by default; set DATABASE_URL + R2_* for Neon + R2)
cargo run -p engram-server

# Connect a device & run E2EE sync
cargo run -p engram-cli -- login --server http://127.0.0.1:47890
cargo run -p engram-cli -- sync --passphrase "your-secret-passphrase"

# Streamable HTTP MCP (Grok Bot / remote MCP clients)
# Runs automatically on the daemon at http://127.0.0.1:47821/mcp
# Generate a bearer token before exposing over ngrok or Tailscale Funnel:
engram mcp-token

# Build the native macOS .app bundle
chmod +x scripts/build-macos-app.sh
./scripts/build-macos-app.sh
```

## Enabling TypeSafe Jev Classifier

Edit `~/Engram/engram.toml`:

```toml
[classifier]
provider = "jev"
endpoint = "https://api.typesafe.ai/v1/systemone" # or OpenRouter
model = "typesafe/jev-router"
api_key_env = "TYPESAFE_API_KEY"
confidence_threshold = 0.75
```

## Production Sync Backend (Neon + Cloudflare R2)

Set these environment variables when running `engram-server`:

```bash
DATABASE_URL="postgres://..."
R2_ENDPOINT="https://<account-id>.r2.cloudflarestorage.com"
R2_BUCKET="engram-vault-blobs"
R2_ACCESS_KEY_ID="..."
R2_SECRET_ACCESS_KEY="..."
R2_REGION="auto"
```
