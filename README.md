# That Thing

[thatthing.app](https://thatthing.app) · [Remote MCP](#remote-mcp-on-macos)

The Mac app is **That Thing.app**. The CLI is `thing`, and MCP configurations use `thatthing`. The vault lives in `~/ThatThing`. An install from before the rename moves to the new names the first time 0.2.0 starts; [the 0.2.0 release notes](docs/release-notes/0.2.0.md) list what moves.

Save a reference once, along with the reason you want it. Find it again on your Mac or through any connected MCP client. The vault consists of local Markdown files and attachments. That Thing builds its search index from those files.

## Start with a selection

1. Press **⌥ Space** to save the active page, selection or a note. Add a few words about when you want to find it. Paste clipboard content explicitly with **⌘V**.
2. Select a passage and press **⌥K**. A small panel shows the saved page, your reason for saving it and related saves. Save a highlight or ask about it in place. If the app cannot read your selection, paste it into the panel. **⌥⌘K** opens the main Ask window. Remap any of the three shortcuts in Settings → Capture.
3. Read a matched passage, open a timestamped YouTube link, or check specific saves before submitting a question to your configured agent. Linked saves are optional. Follow-ups include up to three earlier completed turns and reuse the previous sources by default. Start a new question to clear that context.

## What's included

- **Agent recall.** Connect a client in Settings → Agents. Ask it to use `brain_recall` with a short task description and an optional project name. The project affects ranking. Use a Space filter to limit results.
- **Permissions.** Settings → Agents → Manage controls MCP access and shows recent reads. Existing connections keep full access until you save a policy. Reconnect older clients to give them named profiles. HTTP clients use the default profile. [Permission model and CLI](docs/agent-access.md).
- **iPhone capture.** The app and share extension queue links, text and images offline. For optional transfer, choose the same private Files folder on iPhone and in Settings → Sync and devices → iPhone imports on Mac. The files are plain JSON and remain in that folder. This route is separate from encrypted vault sync. [Build and signing guide](apps/ios/README.md).
- **Vault recovery.** Run `thing reindex` to report unreadable, malformed or duplicate files. That Thing keeps the previous index entry for unreadable paths. Repair the reported file and reindex to refresh it. Files you deliberately remove leave the index.
- **Retrieval quality.** [Run the labeled evaluation and scale benchmark](evals/retrieval/README.md). The Vault pane counts distinct saves opened in the last seven days at least a week after capture, including agent reads. This local count measures opens, not whether a result was useful.
- **Data sharing.** Asking an agent sends the question, bounded conversation history and retrieved excerpts to the chosen agent. External enrichment and classification providers have their own data flows. Optional encrypted vault sync is described below.

## Monorepo Layout

```text
thatthing/
├── crates/
│   ├── protocol/    # Shared Rust types for vault, captures, MCP, sync, and daemon HTTP API
│   ├── crypto/      # Argon2id KDF + XChaCha20-Poly1305 file E2EE + BLAKE3 hashing
│   ├── core/        # Vault config, Markdown capture I/O, secret scrubbing, harness adapters
│   ├── index/       # SQLite FTS5 + fuzzy hybrid search, URL enrichers, Space classifier
│   ├── sync/        # E2EE delta sync engine + conflict-copy preservation
│   ├── mcp/         # Fast JSON-RPC 2.0 MCP server (stdio + Streamable HTTP)
│   ├── tunnel/      # Authenticated remote MCP listener and Cloudflare connector supervisor
│   ├── server/      # Axum sync server (local SQLite/blobs OR Neon Postgres + Cloudflare R2)
│   ├── daemon/      # HTTP routes, shared state and file watching
│   ├── agent-bridge/ # Ask and handoff drivers
│   └── cli/         # Packaged as the thing CLI
├── apps/
│   ├── macos/       # Native SwiftUI + AppKit app (⌥ Space Capture HUD, ⌥K Recall HUD, Reader)
│   ├── ios/         # Capture companion, share extension and shared file format
│   └── web/         # Marketing website (static Astro)
└── scripts/
    └── build-macos-app.sh
```

## Quick Start

### 1. Build & Test the Rust Core

```bash
# Run all unit + live daemon E2E tests
./scripts/check.sh --rust

# Initialize your vault (defaults to ~/ThatThing)
cargo run -p thatthing-cli -- init

# Connect That Thing MCP to every detected AI app on your Mac
cargo run -p thatthing-cli -- connect all
```

### 2. Build & Launch the Native macOS App

```bash
# Build the native SwiftUI app directly (uses Xcode's Swift toolchain)
(cd apps/macos && xcrun swift build)

# Install cloudflared on the build machine so the signed app can bundle it and its license.
brew install cloudflared
./scripts/build-macos-app.sh
open "apps/macos/That Thing.app"
```

### Remote MCP on macOS

The packaged app includes the That Thing tunnel helper and Cloudflare connector. Remote access starts off. To connect an agent running on another machine, open **Settings → Agents → Remote MCP**.

1. Create a dedicated Cloudflare Tunnel with a published application on a hostname you control. Set the path to `^/mcp$` and the service to `http://127.0.0.1:53648`. Leave the original Host header intact. Keep all other paths closed.
2. In **Set up**, enter the hostname and the Cloudflare tunnel token. That Thing creates a separate bearer token for MCP clients. Keep the connector token private to this Mac.
3. Review **MCP permissions → Default** before sharing access. Without a policy, clients have full access. Use **Copy URL** and **Copy token** for a remote client, or **Copy config** for a client that accepts MCP JSON. Both the token and the copied configuration are secret.
4. To give one client its own permissions, use **Add client** under **Remote clients**. Each client gets a separate token that you can replace or revoke alone. See [agent access](docs/agent-access.md#one-token-per-remote-client).

The login job runs the helper inside the app bundle. The Mac must be awake and its local daemon running. The connection status reports Cloudflare connectivity. Toggle off to stop the listener and connector and remove the login job. Toggle back on after moving the app. **Rotate token** invalidates the previous shared token for subsequent requests.

The helper accepts only authenticated GET, POST and DELETE requests to `/mcp`. It forwards them to the default loopback daemon. It never sends the shared remote token, but it does pass on a named client's token, because the daemon uses it to pick that client's permissions. If the local daemon has its own token from `thing mcp-token`, the helper reads it from the vault config and sends it. A token set only through `THATTHING_MCP_TOKEN` is not visible to the helper, so those requests fail with a 502. The remote token and connector credentials are private files under `~/Library/Application Support/ThatThing/tunnel`, outside the synced vault.

### 3. CLI Usage

The bundled CLI is at `/Applications/That Thing.app/Contents/Resources/thing`. Add its directory to your shell path for the commands below.

```sh
export PATH="/Applications/That Thing.app/Contents/Resources:$PATH"
```

```bash
# Capture a URL or note with intent
thing capture "https://youtube.com/watch?v=demo" \
  --intent "save this video for pacing & editing inspiration #video"

# Hybrid search (tolerates typos; filter by --space, --type, --pinned)
thing search "editing inspiraton"

# Read a full capture or inspect Spaces & status
thing get <id>
thing spaces
thing status

# Inspect connected AI harnesses and connect one or all
thing scan
thing connect all

# Streamable HTTP MCP endpoint (runs automatically with `thing daemon` at /mcp)
# Set a token on the daemon itself for a separately managed HTTP setup:
thing mcp-token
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

## Optional: End-to-End Encrypted Sync (`thatthing-server`)

```bash
# Start a sync server (uses local SQLite + blobs by default)
cargo run -p thatthing-server

# Register this device & run a sync cycle (passphrase never leaves your device)
thing login --server http://127.0.0.1:47890
thing sync --passphrase "your-secret-passphrase"
```

For production sync on **Neon Postgres + Cloudflare R2**, set these environment variables when running `thatthing-server`:

```bash
DATABASE_URL="postgres://..."
R2_ENDPOINT="https://<account-id>.r2.cloudflarestorage.com"
R2_BUCKET="thatthing-vault-blobs"
R2_ACCESS_KEY_ID="..."
R2_SECRET_ACCESS_KEY="..."
R2_REGION="auto"
```
