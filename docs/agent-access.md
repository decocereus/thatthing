# Agent access

That Thing can limit what each AI app does through MCP: which Spaces it sees, whether it can change or
delete captures, and whether it can read or edit `profile.md`. Every MCP tool call is also written to a
local audit log, so you can check what an agent read.

## How an agent is identified

Permissions follow the **launch profile**, not the name the client reports.

- `thing connect <app>` writes `thing --vault <vault> mcp --profile <app>` into that app's MCP config,
  for example `--profile claude-code` or `--profile codex`. The profile comes from a config file on this
  Mac, so a client cannot pick it at runtime.
- The `clientInfo.name` an MCP client sends, the HTTP `?agent=` query and the `X-That Thing-Agent` header are
  only labels for the activity feed and the audit log. They never choose a profile.
- A remote client with its own token uses the profile with that token's name. See
  [One token per remote client](#one-token-per-remote-client).
- A stdio server started without `--profile`, the shared remote token, and any other connection to the
  daemon's HTTP `/mcp` endpoint use the `default` profile.

Apps connected before this change have no `--profile` in their config. Run `thing connect all` again to
give each one its own profile.

## Session startup and CLI context

`thing context` and the Claude Code session-start hook print nothing unless the process receives
`THING_CONTEXT_TOKEN` for a named client with its own entry in the local policy file. Existing hooks
without this credential stay silent after the upgrade. The shared token and default rule cannot grant
startup access. A missing daemon, invalid policy or revoked token also produces no output.

The daemon checks the bearer token on each request to `/api/context`. It includes the profile only
with profile read or write permission. Project saves require `read` and come only from allowed Spaces.
Hook input can identify the project but cannot choose a permission profile.

This token also grants the client's MCP permissions. Use a dedicated read-only client and pass its
token only to the trusted hook process. Keep it out of command arguments, hook files and agent prompts.
These controls govern context output. An app with unrestricted local shell or filesystem access can
still read local files or use the desktop app's local APIs.

## Turning MCP permissions on

With no policy file, MCP agents have full access. To start with safe defaults:

```sh
thing agents set default
```

That creates `<vault>/.thatthing/agent-policy.toml`. The `.thatthing` folder is never synced, so permissions stay
on this Mac. Once the file exists, the defaults are:

| Setting   | Default | Covers |
| --------- | ------- | ------ |
| `read`    | `true`  | `brain_search`, `brain_recall`, `brain_recent`, `brain_get`, `brain_related`, `brain_graph`, `brain_review`, `brain_list_spaces`, `setup_status` |
| `video`   | `true`  | `brain_video_transcript`, `brain_video_frames` (also needs `read`) |
| `write`   | `false` | `brain_capture`, `brain_capture_batch`, `brain_update`, `brain_link`, `brain_unlink`, `brain_space_create` |
| `delete`  | `false` | `brain_delete`, `brain_space_delete`, and `brain_update` with any `status` other than `active` |
| `profile` | `read`  | `none`, `read` (`brain_profile_get`) or `write` (adds `brain_profile_update`) |
| `spaces`  | `["*"]` | Space slugs the agent may see and change. `*` means all |

A profile without an entry in the file uses `[default]`. A field left out of a profile takes the value
in the table above, not the value from `[default]`.

Any tool the policy doesn't name is refused once the file exists. If the file can't be parsed, every
tool call is refused until it is fixed.

## One token per remote client

Every remote client can use the shared token from Settings, and they all get the `default` permissions. To tell
clients apart, give each one its own token in **Settings → Agents → Remote clients**, or with the CLI:

```sh
thing agents token create zuko          # prints the token once
thing agents set zuko --write on --profile-access write
thing agents token list                 # when each client was last seen
thing agents token rotate zuko
thing agents token revoke zuko
```

The name is also the permission profile, the name on the edits the client makes, and the profile in the audit log.
A client can't change it. A name with no entry in the policy file uses `default`, so a new client starts with the
same access as the shared token. A name you already use for a local app, such as `codex`, shares that app's
permissions.

Only a hash of each token is kept, in `<vault>/.thatthing/remote-clients.json`. Rotating or revoking takes effect on
the next request. The shared token keeps working until you rotate it. `setup_status` lists remote clients with the
time each was last seen. An agent limited to some Spaces only sees itself there.

## Profile changes

`brain_profile_get` returns `can_update`, so an agent knows whether it may call `brain_profile_update` before it
starts an interview or export. Each change keeps the text it replaced, with the time and the agent that made it, in
`<vault>/.thatthing/history/profile/`. The newest 50 versions are kept on this Mac and never sync.

Only agents with `profile = "write"` can list, read or restore earlier versions, because a version may hold text
you removed on purpose.

## Examples

```sh
thing agents set claude-code --write on --spaces building,reading
thing agents set codex --write on --delete on --all-spaces
thing agents set cursor --profile-access none
thing agents set default --read on --write off --spaces inbox
thing agents list
thing agents remove cursor
```

The file is plain TOML and can be edited by hand:

```toml
[default]
read = true
write = false
delete = false
video = true
profile = "read"
spaces = ["*"]

[profiles.claude-code]
write = true
spaces = ["building", "reading"]

[profiles.codex]
write = true
delete = true
profile = "write"
```

Changes apply to the next tool call. No restart is needed.

## Notes an agent keeps up to date

An agent can save a note with a `key`, such as `about-me/bots` or `people/ana`. Saving the same key again updates
that note's title, intent and text instead of adding another note. It never moves the note, changes its group or
pin, or removes your tags. If you edited the note since the agent's last save, the agent gets your text back and
nothing changes until it sends `overwrite: true`. A note you archived stays archived.

`brain_capture_batch` saves up to 50 notes and links, and the connections between them, in one call. If any item
fails, nothing is saved. Sending the same batch twice adds nothing.

Each edit keeps the text it replaced in `<vault>/.thatthing/history/captures/`. Agents with `write = true` can list
earlier versions and read one through `brain_get`. Deleting a note for good also deletes its earlier versions.

## Facts and review

An agent can save a note with a `source`, a `confidence` (`high`, `medium` or `low`), an `as_of` date and the older
note it `supersedes`. These are stored under `fact` in the note's frontmatter, and the app shows them under the
title. Search results mark a note that another note replaces as `superseded`.

`brain_review` lists facts worth checking: replaced notes that are still active, low confidence, nothing confirmed
for 180 days, and pairs that may contradict each other. It compares meaning only, so it can't tell which note is
right, and it changes nothing. Linking two notes with `brain_link` means both are right and takes the pair off the
list.

## Secrets

The server refuses to save agent text that looks like it holds an API key, access token, password, private key, card
number or bank account number, and says what it found without repeating it. An agent can pass
`allow_sensitive: true` after you say you want to keep the text. The check looks for known patterns, so it can miss
a secret. Captures you make in the app are not checked.

There is no "private" flag on a note. To keep notes from an agent, put them in their own Space and leave that Space
out of the agent's `spaces` list.

## What a Space allowlist covers

When `spaces` is not `*`, the server checks every way a tool can reach a capture:

- Search, recent and related results only include captures in allowed Spaces. Asking for another Space
  is refused.
- `brain_get`, the video tools, `brain_related`, `brain_update` and `brain_delete` refuse captures in other
  Spaces, including when given an ID prefix.
- Links to captures or Spaces outside the allowlist are removed from `brain_get` output. `brain_link` and
  `brain_unlink` refuse when either end is outside it.
- `brain_update` can't move a capture into another Space or add links to hidden captures. It also refuses
  to replace a capture's links when that would drop hidden ones; use `links_mode: "merge"` instead.
- `brain_graph` refuses roots in other Spaces and removes their nodes, edges and anchors. Totals only count
  allowed Spaces.
- `brain_list_spaces` lists only allowed Spaces and leaves out whole-brain counts.
- `brain_capture` and `brain_capture_batch` without a `space` save into the first allowed Space in alphabetical order. A duplicate
  that lives in a hidden Space is reported without its details.
- Creating or deleting Spaces needs an allowlist of `*`.
- `tools/list` only shows the tools the profile may call.

## Recent reads

Each tool call is appended to `<vault>/.thatthing/agent-audit.jsonl` (mode 0600). The file rotates to
`agent-audit.1.jsonl` after 2 MB. Each line records the time, the profile, whether that profile came from
a trusted launch, the client's self-reported name, the tool, its class, whether it was allowed, the
reason for a refusal, and the capture IDs it returned or touched.

```sh
thing agents reads                     # last 20 reads by any agent
thing agents reads --profile codex -l 50
thing agents reads --all               # include writes and deletes
thing agents reads --denied            # only refused calls
thing agents reads --json
```

## Limits

- The policy covers MCP only. The daemon's REST API on `127.0.0.1` serves the That Thing app and is not
  filtered by agent profile.
- An agent that can run shell commands as you can edit `.thatthing/agent-policy.toml` or start
  `thing mcp --profile <other>`. The policy is meant for agents that only reach That Thing through MCP. It
  doesn't sandbox an agent that has shell access.
