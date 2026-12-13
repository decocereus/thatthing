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
- A stdio server started without `--profile`, and every connection to the daemon's HTTP `/mcp`
  endpoint, uses the `default` profile.

Apps connected before this change have no `--profile` in their config. Run `thing connect all` again to
give each one its own profile.

## Turning permissions on

With no policy file, every agent has full access, the same as before. To start with safe defaults:

```sh
thing agents set default
```

That creates `<vault>/.engram/agent-policy.toml`. The `.engram` folder is never synced, so permissions stay
on this Mac. Once the file exists, the defaults are:

| Setting   | Default | Covers |
| --------- | ------- | ------ |
| `read`    | `true`  | `brain_search`, `brain_recall`, `brain_recent`, `brain_get`, `brain_related`, `brain_graph`, `brain_list_spaces`, `setup_status` |
| `video`   | `true`  | `brain_video_transcript`, `brain_video_frames` (also needs `read`) |
| `write`   | `false` | `brain_capture`, `brain_update`, `brain_link`, `brain_unlink`, `brain_space_create` |
| `delete`  | `false` | `brain_delete`, `brain_space_delete`, and `brain_update` with any `status` other than `active` |
| `profile` | `read`  | `none`, `read` (`brain_profile_get`) or `write` (adds `brain_profile_update`) |
| `spaces`  | `["*"]` | Space slugs the agent may see and change. `*` means all |

A profile without an entry in the file uses `[default]`. A field left out of a profile takes the value
in the table above, not the value from `[default]`.

Any tool the policy doesn't name is refused once the file exists. If the file can't be parsed, every
tool call is refused until it is fixed.

## Profile changes

`brain_profile_get` returns `can_update`, so an agent knows whether it may call `brain_profile_update` before it
starts an interview or export. Each change keeps the text it replaced, with the time and the agent that made it, in
`<vault>/.engram/history/profile/`. The newest 50 versions are kept on this Mac and never sync.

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
- `brain_capture` without a `space` saves into the first allowed Space in alphabetical order. A duplicate
  that lives in a hidden Space is reported without its details.
- Creating or deleting Spaces needs an allowlist of `*`.
- `tools/list` only shows the tools the profile may call.

## Recent reads

Each tool call is appended to `<vault>/.engram/agent-audit.jsonl` (mode 0600). The file rotates to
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
- An agent that can run shell commands as you can edit `.engram/agent-policy.toml` or start
  `thing mcp --profile <other>`. The policy is meant for agents that only reach That Thing through MCP. It
  doesn't sandbox an agent that has shell access.
