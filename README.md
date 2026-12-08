# Engram

**Local-First Capture & Second Brain for Every AI Agent.**

Save anything worth remembering — YouTube videos, X threads & Articles, paywalled essays, screenshots, highlights, and notes — tagged with a 1-line **intent** (*"show me when I ask for video editing inspiration"*). Everything lives as plain Markdown files in your own folder (`~/Engram`) and is instantly recallable by **every AI agent you use** via MCP.

## Highlights

- **Native macOS App (`apps/macos/`) — Zero Browser Extension Needed:**
  - **`⌥⌘E` Quick Capture HUD:** Floating glass panel that grabs your active browser tab, selected highlight (with a **Highlight vs. Full Page** toggle), clipboard image, or interactive region screenshot, plus drag-and-drop (links, text, images), live metadata & duplicate detection, and inline `#hashtags`.
  - **Zero-Extension Deep Page Extraction:** Reads live logged-in/paywalled articles (Substack, Medium, Notion, internal docs), X threads & X Articles, and YouTube playback timestamps (`?t=<secs>`) directly from your active browser or Electron app via two-tier native extraction (AppleScript active-tab JS when enabled + universal macOS Accessibility `AXWebArea` fallback).
  - **`⌥⌘K` Instant Recall HUD:** Keyboard-driven hybrid search across your entire Second Brain from any app — open the source, jump to the full reader, or copy clean agent-ready Markdown (`⌘C`).
  - **3-Column Reader & Inspector:** Filter by Space, type, pin, or archive; edit titles, intents, tags, spaces, and Markdown bodies inline; re-enrich captures on demand; click YouTube transcript timestamps; and connect agents in one click.
- **Deep Enrichment & Hybrid Local Search:**
  - Automatically enriches YouTube links (title, duration, channel, timestamped transcripts), X posts & Articles, and web pages (clean Readability Markdown).
  - Auto-routes captures into Spaces using a fast local classifier (or optional **TypeSafe Jev** router) and indexes everything in SQLite FTS5 with typo-tolerant fuzzy recall, concept expansion, and pin boosting. External edits in Obsidian or any text editor sync into the index live.
- **1-Click MCP Connection for Every Agent:**
  - Run `engram connect all` (or click **Connect All Detected** in the Mac app) to wire Engram's fast stdio MCP server into **Claude Desktop, Claude Code, Cursor, Codex, Windsurf, OpenCode, and Antigravity**.
  - Exposes `brain_search`, `brain_recent`, `brain_get`, `brain_list_spaces`, `brain_capture`, `brain_update`, `brain_delete`, and `setup_status`.
  - Also serves **Streamable HTTP MCP** at `http://127.0.0.1:47821/mcp` (optional bearer token via `engram mcp-token`) for remote/tunneled MCP clients.
- **Plain Markdown Vault + Optional Day-1 E2EE Sync:**
  - Captures are standard YAML-frontmatter Markdown files under `~/Engram/captures/` with local attachments under `~/Engram/attachments/`.
  - Optional end-to-end encrypted cross-device sync (Argon2id + XChaCha20-Poly1305) across macOS and Linux via `engram-server` (local SQLite/blobs by default, or **Neon Postgres + Cloudflare R2**).

## Monorepo Layout

```text
engram/
├── crates/
│   ├── protocol/    # Shared Rust types for vault, captures, MCP, sync, and daemon HTTP API
│   ├── crypto/      # Argon2id KDF + XChaCha20-Poly1305 file E2EE + BLAKE3 hashing
│   ├── core/        # Vault config, Markdown capture I/O, secret scrubbing, harness adapters
│   ├── index/       # SQLite FTS5 + fuzzy hybrid search, URL enrichers, Space classifier
│   ├── sync/        # E2EE delta sync engine + conflict-copy preservation
│   ├── mcp/         # Fast JSON-RPC 2.0 MCP server (stdio + Streamable HTTP)
│   ├── server/      # Axum sync server (local SQLite/blobs OR Neon Postgres + Cloudflare R2)
│   └── cli/         # Single `engram` binary (CLI + MCP server + local HTTP daemon)
├── apps/
│   ├── macos/       # Native SwiftUI + AppKit app (⌥⌘E Capture HUD, ⌥⌘K Recall HUD, Reader)
│   └── web/         # Marketing website (static Astro)
└── scripts/
    └── build-macos-app.sh
```

## Quick Start

### 1. Build & Test the Rust Core

```bash
# Run all unit + live daemon E2E tests
cargo test --workspace --all-targets

# Initialize your vault (defaults to ~/Engram)
cargo run -p engram-cli -- init

# Connect Engram MCP to every detected AI app on your Mac
cargo run -p engram-cli -- connect all
```

### 2. Build & Launch the Native macOS App

```bash
# Build the native SwiftUI app directly (uses Xcode's Swift toolchain)
cd apps/macos && xcrun swift build

# Or build the self-contained Engram.app bundle (bundles the release `engram` daemon binary)
./scripts/build-macos-app.sh
open apps/macos/Engram.app
```

### 3. CLI Usage

```bash
# Capture a URL or note with intent
engram capture "https://youtube.com/watch?v=demo" \
  --intent "save this video for pacing & editing inspiration #video"

# Hybrid search (tolerates typos; filter by --space, --type, --pinned)
engram search "editing inspiraton"

# Read a full capture or inspect Spaces & status
engram get <id>
engram spaces
engram status

# Inspect connected AI harnesses and connect one or all
engram scan
engram connect all

# Streamable HTTP MCP endpoint (runs automatically with `engram daemon` at /mcp)
# Generate a bearer token before exposing via Tailscale Funnel or ngrok:
engram mcp-token
```

## Optional: TypeSafe Jev Classifier

By default Engram classifies Spaces 100% locally and offline. To enable LLM routing with TypeSafe Jev (or any OpenAI-compatible endpoint), edit `~/Engram/engram.toml`:

```toml
[classifier]
provider = "jev"
endpoint = "https://api.typesafe.ai/v1/systemone" # or OpenRouter
model = "typesafe/jev-router"
api_key_env = "TYPESAFE_API_KEY"
confidence_threshold = 0.75
```

## Optional: Decisions API (routing, groups, image types, links)

After every save, a background Decisions pass files inbox captures, picks an existing sub-group, labels screenshots (`ui-design`, `code`, `tweet`, …), adds behavioral tags, and links captures to other areas and related captures. It never overrides a space, group, category or link you set. With no API key it runs offline on local rules.

```toml
[decisions]
provider = "auto"            # auto | local | gemini-decisions | jev | custom
# endpoint = "https://..."   # required for custom (BYO endpoint or proxy)
# model = "gemini-decision-1"
# api_key_env = "GEMINI_API_KEY"   # the env var name; keys are never stored here
confidence_threshold = 0.70
link_threshold = 0.72
```

`auto` uses Gemini Decisions when `GEMINI_API_KEY` is set, else Jev when `TYPESAFE_API_KEY` is set, else local rules. Failed remote calls fall back to local rules. Re-run a pass with `POST /api/captures/{id}/analyze`.

## Optional: End-to-End Encrypted Sync (`engram-server`)

```bash
# Start a sync server (uses local SQLite + blobs by default)
cargo run -p engram-server

# Register this device & run a sync cycle (passphrase never leaves your device)
engram login --server http://127.0.0.1:47890
engram sync --passphrase "your-secret-passphrase"
```

For production sync on **Neon Postgres + Cloudflare R2**, set these environment variables when running `engram-server`:

```bash
DATABASE_URL="postgres://..."
R2_ENDPOINT="https://<account-id>.r2.cloudflarestorage.com"
R2_BUCKET="engram-vault-blobs"
R2_ACCESS_KEY_ID="..."
R2_SECRET_ACCESS_KEY="..."
R2_REGION="auto"
```
