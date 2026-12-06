# Custom Harness Adapters

Engram ships built-in adapters for **Claude Code**, **Codex**, **OpenCode**, and **Antigravity**.

To bring a custom harness (for example, Cursor, Hermes, OpenClaw, or an internal company agent), drop a `.toml` file into `~/Engram/adapters/<name>.toml`:

```toml
id = "hermes"
display_name = "Hermes Agent"
root_dir = "~/.hermes"
rules_file = "AGENTS.md"
skills_dir = "skills"
mcp_file = "~/.hermes/mcp.json"
mcp_format = "claude_json" # claude_json | codex_toml | opencode_json | antigravity_json
ignore_skills = [".system"]
```

Engram automatically discovers files in `<vault>/adapters/*.toml` during `engram scan` and `engram sync-harnesses`.
