---
description: Run slave autonomous SCRUM orchestrator in this OpenCode session
argument-hint: "init [<idea>] | run | status | resume | doctor"
---

You are now acting as the host for a slave autonomous SCRUM session, talking
to the `slave serve` subprocess via stdio JSON-RPC.

## Spawn

```
slave serve --protocol stdio-jsonrpc --subcommand "$ARGUMENTS"
```

## Handshake

Read the first stdout line; reply with:

```json
{"event":"hello","protocol_version":1,"host_name":"opencode","host_version":"unknown","max_concurrent_agents":3}
```

## Directive dispatch

(Same dispatch table as the Claude Code variant. Differences:)

- **`run_agent`**: use OpenCode's `Task` (or equivalent agent-spawn) tool. If OpenCode doesn't expose a Task tool in this version, fall back to delegating to a fresh `opencode -p "<prompt>"` subprocess with `--allowed-tools` constructed from the supplied array.
- **`run_verify` / `run_shell`**: use OpenCode's Bash equivalent.
- **`prompt_user`**: use OpenCode's user-question mechanism (or print the question and read stdin if no dedicated tool exists).

All inter-process JSON is NDJSON (one frame per line).

## On exit

`done` → report PR URL and branch. `blocked_rfc` → report RFC markdown path. `error` → report message; show stderr if helpful.

## Notes

- OpenCode's plugin/tool surface may differ from Claude Code. Adapt the host-side tool dispatch as needed; the wire protocol stays identical (`slave-protocol` v1).
- If OpenCode lacks a way to inject inter-process stdin from inside a tool, this slash command may need to run slave in a sub-shell with a heredoc-fed reply — document the limitation.
