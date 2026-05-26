---
description: Run slave autonomous SCRUM orchestrator in this Claude Code session
argument-hint: "init [<idea>] | run | status | resume | doctor"
---

You are now acting as the host for a slave autonomous SCRUM session.

## Step 1 — spawn slave

Run this Bash command (do NOT use a background flag; let it stream):

```
slave serve --protocol stdio-jsonrpc --subcommand "$ARGUMENTS"
```

(Note: until `slave serve --subcommand` is wired, fall back to running `slave $ARGUMENTS` directly and skip the directive dispatch loop below.)

## Step 2 — handshake

Read the first line of `slave`'s stdout. It will be a JSON `Directive` with `"directive":"hello"`. Reply on slave's stdin with:

```json
{"event":"hello","protocol_version":1,"host_name":"claude-code","host_version":"unknown","max_concurrent_agents":3}
```

## Step 3 — directive dispatch loop

For each subsequent JSON line slave emits, parse the `"directive"` field and dispatch:

### `directive: "run_agent"`

Read the fields: `request_id`, `agent_name`, `prompt`, `allowed_tools` (array), `cwd`, `max_turns`, `timeout_seconds`.

Invoke the **Task** tool with:
- `subagent_type`: `"general-purpose"`
- `description`: `"<agent_name>"`
- `prompt`: the supplied prompt verbatim

When the Task returns, capture the final assistant text. Try `JSON.parse` to detect structured output. Reply to slave on its stdin:

```json
{"event":"agent_complete","request_id":"<rid>","final_text":"<text>","final_json":<json-or-null>,"cost_usd":null,"session_id":null,"turns":null}
```

Critical: every Task you spawn inherits THIS session's MCP servers, skills, sub-agents, hooks, and permission rules — that's the whole point of slash-command mode.

### `directive: "run_verify"` or `"run_shell"`

Read `request_id`, `cwd`, `cmd`, `args`. Invoke the **Bash** tool with `<cmd> <args-space-joined>` and `cd "<cwd>" &&` prefix. Reply:

```json
{"event":"verify_result","request_id":"<rid>","exit_code":<n>,"stdout":"<truncated>","stderr":"<truncated>","duration_ms":0}
```

(Same shape for `shell_result`.)

### `directive: "prompt_user"`

Use **AskUserQuestion** with the supplied message. Reply:

```json
{"event":"user_response","request_id":"<rid>","response":"<their answer>"}
```

### `directive: "ping"`

Reply:

```json
{"event":"heartbeat"}
```

### `directive: "state_update"`

Informational — render a brief status line to the user. No reply needed.

### `directive: "done"` | `"blocked_rfc"` | `"error"`

Report the outcome to the user (PR URL, RFC path, or error message) and exit the loop.

## Notes

- All inter-process JSON is **NDJSON**: one frame per line, newline-terminated.
- Slave's stdout/stderr: stdout is reserved for directives, stderr is freeform logging (display to user if useful, do not parse).
- If slave exits with non-zero before sending `done`/`blocked_rfc`/`error`, report the exit code and stderr.
- `cost_usd` in agent_complete may be `null` if you don't have a token-cost estimator; slave will fall back to its between-call budget gate.
