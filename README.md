# slave

**Autonomous AGILE/SCRUM orchestrator written in Rust.**
Describe an idea once, review the generated sprint plan, then run one command and walk away — slave drives every sprint to a green PR.

> Inspired by [Zarnir/autonomous-agents](https://github.com/Zarnir/autonomous-agents). Rebuilt in Rust with parallel story execution, a ratatui TUI, a single human-review gate, and three pluggable LLM runtimes (Claude Code CLI, OpenCode CLI, Anthropic SDK direct).

---

## Table of contents

1. [What slave does](#what-slave-does)
2. [Current build status](#current-build-status)
3. [How it's deployed (three surfaces, one engine)](#how-its-deployed-three-surfaces-one-engine)
4. [Prerequisites](#prerequisites)
5. [Installation](#installation)
6. [Project structure](#project-structure)
7. [Getting started — first project walkthrough](#getting-started--first-project-walkthrough)
8. [Command reference](#command-reference)
9. [Integration: Claude Code slash command](#integration-claude-code-slash-command)
10. [Integration: OpenCode slash command](#integration-opencode-slash-command)
11. [Integration: Standalone CLI](#integration-standalone-cli)
12. [Integration: Library / Anthropic SDK / headless](#integration-library--anthropic-sdk--headless)
13. [Configuration](#configuration)
14. [Agents — how prompts work, how to override them](#agents--how-prompts-work-how-to-override-them)
15. [State, persistence, and crash recovery](#state-persistence-and-crash-recovery)
16. [Verify presets (polyglot)](#verify-presets-polyglot)
17. [Troubleshooting — `slave doctor`](#troubleshooting--slave-doctor)
18. [Development setup](#development-setup)
19. [Roadmap](#roadmap)
20. [FAQ](#faq)
21. [License](#license)

---

## What slave does

You give slave a one-line idea ("build a tiny CSV-to-JSON CLI with a `--pretty` flag"). It:

1. Runs an `@architect` agent to produce a tech-architecture brief, then `@sprint-planner` to produce `spec.md` (epics → sprints → stories with acceptance criteria + `files_to_touch` globs).
2. **Pauses for human review** — you open `.slave/spec.md` in your editor, tweak anything, and approve in the TUI.
3. From there, **one command runs every sprint to done**. For each story slave:
   - Spins up a dedicated `git worktree`
   - Runs `@test` (write failing tests first)
   - Verifies tests actually fail
   - Runs `@make` (implement until tests pass)
   - Runs the real toolchain (`cargo test`, `npm test`, `pytest`, …) — never trusts agent claims
   - Audits the diff against `files_to_touch` via `@guard`
   - Runs `@commit` to write a conventional commit
   - Serializes the merge back to the feature branch
4. Runs `@retro` and `@release` per sprint, then opens a PR (`gh pr create`) when the backlog is empty.
5. Tracks every dollar via a hard budget cap (`--max-cost`) that survives subprocess crashes.

Stories that share no files run **in parallel** (configurable `--parallel <n>`). Everything persists atomically to `.slave/progress.json` — kill the process at any point, `slave resume`, pick up exactly where you stopped.

---

## Current build status

**slave is in active development.** Today (v0.0.1) the foundation crates compile and pass tests; the user-facing commands and the slash-command bridge are scaffolded but not yet functional end-to-end.

| Layer | Crate | Status | Tests |
|---|---|---|---|
| Pure domain | `slave-core` | ✅ Built | 19 passing |
| Persistence + locking | `slave-persist` | ✅ Built | 11 passing |
| Wire protocol for slash mode | `slave-protocol` | ✅ Built | 21 passing |
| LLM runner adapters | `slave-runner` | 🚧 Stub | — |
| Agent registry + Jinja | `slave-agents` | 🚧 Stub | — |
| Git / worktree / merge | `slave-vcs` | 🚧 Stub | — |
| Polyglot verify | `slave-verify` | 🚧 Stub | — |
| Sprint loop + scheduler + serve | `slave-orchestrator` | 🚧 Stub | — |
| ratatui TUI + clap commands | `slave-cli` | 🚧 Stub (binary prints placeholder) | — |
| Tracing → TUI bridge | `slave-telemetry` | 🚧 Stub | — |

**What you can actually do today:**

```bash
git clone https://github.com/<your-org>/im-a-slave
cd im-a-slave
cargo test --workspace         # 51 tests pass
cargo build --release           # binary builds at target/release/slave (placeholder)
target/release/slave            # prints: "slave v0.0.1 — scaffolding; commands not yet implemented"
```

Everything below describes the **target** user experience as defined by the approved plan at `~/.claude/plans/spawn-a-team-of-keen-hennessy.md`. As each crate fills in, the corresponding section becomes live. PRs welcome — see [Development setup](#development-setup) and [Roadmap](#roadmap).

---

## How it's deployed (three surfaces, one engine)

Slave is **one Rust state machine** with three ways to talk to it. Pick whichever matches your workflow:

### A. Standalone CLI

```bash
slave init --idea "..."
slave run
```

The binary owns everything: state, persistence, parallel scheduler, **and** the LLM calls (spawned as `claude -p` / `opencode -p` / Anthropic SDK requests depending on the configured runtime adapter).

**Use when:** you want a self-contained "set it and forget it" tool, CI/cron jobs, automation scripts.

### B. Slash command inside Claude Code or OpenCode

```
# In a Claude Code or OpenCode session:
> /slave init "..."
> /slave run
```

The slash command spawns `slave serve --protocol stdio-jsonrpc` as a subprocess. The Rust binary owns state + persistence; **but the actual LLM calls happen in the host session via its native `Task` tool**, which means every agent invocation inherits:
- The MCP servers you've configured for that session
- The skills you've installed
- The sub-agents you've defined
- Your hook configuration
- Your permission rules

**Use when:** you've already invested in MCP servers / skills / sub-agents / hooks and want slave's structured sprint-loop to drive them.

### C. Library / embedded / headless

```toml
# Cargo.toml
[dependencies]
slave-orchestrator = "0.0.1"
slave-runner = { version = "0.0.1", features = ["runner-sdk"] }
```

Drive the orchestrator from your own Rust code; use `runner-sdk` (direct Anthropic API) to run without any external CLI.

**Use when:** embedding slave into a server, a webhook, a CI runner without claude/opencode installed, or building your own UI on top of slave-orchestrator.

All three modes share **one `.slave/progress.json`** per project — you can mix them. Run a sprint via the slash command, kill the host session, `slave resume` from the standalone CLI to finish it.

---

## Prerequisites

| Tool | Why | Required? |
|---|---|---|
| **Rust 1.75+** | to build slave | yes (only for install-from-source; published binaries forthcoming) |
| **git 2.40+** | worktrees + diffing | yes |
| **`claude` CLI** ([Claude Code](https://docs.anthropic.com/claude/docs/claude-code)) | default runtime adapter | one of claude/opencode (or `runner-sdk` feature) |
| **`opencode` CLI** ([OpenCode](https://opencode.ai)) | alternate runtime adapter | one of claude/opencode |
| **`gh` CLI** ([GitHub CLI](https://cli.github.com)) | auto-open PR at end of run | recommended; falls back to printing branch name |
| **`ANTHROPIC_API_KEY` env var** | only for `runner-sdk` | only if using SDK runtime |

Quick check:

```bash
which claude opencode git gh
claude --version
opencode --version
```

---

## Installation

### One-line install (recommended, when published)

```bash
curl -fsSL https://raw.githubusercontent.com/<your-org>/im-a-slave/main/install.sh | bash
```

This script:
1. Installs Rust if missing (via `rustup`).
2. Runs `cargo install --git ... --bin slave --features all-runners`.
3. Symlinks the binary to `~/.local/bin/slave`.
4. Copies default agent prompts + config to `~/.config/slave/`.
5. **Auto-detects** which host CLIs you have and installs the matching slash commands:
   - Found Claude Code? → installs `~/.claude/commands/slave.md`
   - Found OpenCode? → installs `~/.config/opencode/commands/slave.md`
6. Prints warnings for any missing optional runtimes.

After install, verify:

```bash
slave doctor       # reports detected runtimes, agent registry, host integrations
slave --version
```

### Manual install from source

```bash
# 1. Get Rust (skip if already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# 2. Clone + build
git clone https://github.com/<your-org>/im-a-slave
cd im-a-slave

# 3. Run tests to confirm your toolchain is happy
cargo test --workspace

# 4. Install the binary system-wide with every runtime adapter compiled in
cargo install --path crates/slave-cli --features all-runners --force

# 5. Bootstrap global config + agents + commands
./install.sh        # the script handles steps 3–5 of the one-liner above
```

To install only a subset of runtimes (smaller binary):

```bash
cargo install --path crates/slave-cli --no-default-features --features runner-claude
# or:
cargo install --path crates/slave-cli --no-default-features --features "runner-claude,runner-opencode"
```

### Uninstall

```bash
cargo uninstall slave-cli
rm -rf ~/.config/slave ~/.local/share/slave
rm -f ~/.claude/commands/slave.md ~/.config/opencode/commands/slave.md
```

---

## Project structure

```
im-a-slave/
├── Cargo.toml                    # workspace manifest — declares 10 member crates
├── rust-toolchain.toml           # pins stable + rustfmt + clippy
├── install.sh                    # one-shot installer (binary + config + slash commands)
├── README.md                     # you are here
│
├── assets/                       # ships with the binary; copied to ~/.config/slave/ on install
│   ├── config.default.toml       # global defaults (budget, model, parallelism)
│   ├── agents/                   # 10 default agent prompts (Jinja + TOML frontmatter)
│   │   ├── sprint-planner.md
│   │   ├── architect.md
│   │   ├── test.md
│   │   ├── make.md
│   │   ├── guard.md
│   │   ├── commit.md
│   │   ├── check.md
│   │   ├── simplify.md
│   │   ├── retro.md
│   │   ├── release.md
│   │   └── schemas/              # JSON Schemas validating each agent's output
│   └── commands/                 # slash-command markdown for host integrations
│       ├── claude-code/slave.md  # → installed to ~/.claude/commands/slave.md
│       └── opencode/slave.md     # → installed to ~/.config/opencode/commands/slave.md
│
└── crates/
    ├── slave-cli/                # binary "slave" — clap subcommands + ratatui TUI
    │   └── src/{main.rs, commands/, tui/}
    ├── slave-core/               # pure domain types — state machine, DAG, budget, IDs
    │   └── src/{state, model, budget, dag, error}.rs
    ├── slave-persist/            # atomic writes, paths, flock, sqlite run-history
    │   └── src/{atomic, paths, lock, history, error}.rs
    ├── slave-protocol/           # stdio JSON-RPC wire types for `slave serve`
    │   └── src/{lib, directive, event, error}.rs
    ├── slave-agents/             # agent registry + minijinja + JSON-Schema validation
    │   └── src/{registry, schema}.rs
    ├── slave-runner/             # MULTI-ADAPTER LLM runner (feature-gated)
    │   └── src/{lib, claude_cli, opencode_cli, sdk, stream, cost, mock}.rs
    ├── slave-vcs/                # git, worktrees, scope-audit diffs, serialized merges
    │   └── src/{repo, worktree, diff, merge}.rs
    ├── slave-verify/             # polyglot test/build runner (cargo, npm, pytest, go, gradle)
    │   └── src/{detect, presets, run}.rs
    ├── slave-orchestrator/       # sprint loop, parallel scheduler, RFC, `serve` handler
    │   └── src/{loop, scheduler, story_worker, rfc, server}.rs
    └── slave-telemetry/          # tracing layer that fans out to TUI + log file
        └── src/lib.rs
```

### Files slave creates **per project** (in `<your-project>/.slave/`)

```
.slave/
├── spec.md                  # YOUR human-editable SCRUM spec (epics, sprints, stories)
├── spec.lock.json           # normalised parse of spec.md (regenerated when spec.md changes)
├── progress.json            # state-machine snapshot — atomically written every transition
├── budget.json              # rolling USD tally per agent / per story
├── .lock                    # flock-based lockfile preventing concurrent `slave run`
├── .gitignore               # auto-written to ignore logs/, worktrees/, .lock, budget.json
├── agents/                  # YOUR per-project overrides of default agent prompts
├── worktrees/               # git worktrees per active story: `<sprint>-<story>/`
├── logs/<run-id>/           # captured stdout from each agent invocation (NDJSON)
└── rfcs/                    # markdown blockers when the agent escalates to human review
```

### Files slave keeps **per user** (under XDG / `~/.config/` / `~/.local/share/`)

```
~/.config/slave/
├── config.toml              # global defaults — model, budget cap, parallelism, runtime
├── agents/                  # global overrides of baked-in agent prompts
│   ├── *.md
│   └── schemas/

~/.local/share/slave/
├── history.db               # SQLite — every project & every run, for `slave projects` and `slave history`
└── sessions/<run-id>/       # mirror of project-local logs for cross-project queries

~/.claude/commands/slave.md           # Claude Code slash command (auto-installed if CC detected)
~/.config/opencode/commands/slave.md  # OpenCode slash command (auto-installed if OC detected)
```

---

## Getting started — first project walkthrough

> ⚠️ This section describes the v1 user experience. As of v0.0.1 the commands `init` / `run` / etc. are stubs; only `cargo test` works end-to-end.

### 1. New project (greenfield)

```bash
mkdir my-csv-cli && cd my-csv-cli
slave init --idea "tiny rust CLI that converts CSV to JSON with --pretty and --indent flags"
```

What happens:
- `slave` runs `@architect` and `@sprint-planner` against your idea.
- A `.slave/` directory appears with `spec.md`.
- The TUI opens in **plan-review mode**:

```
┌─ slave plan review · my-csv-cli ──────────────────────────────────┐
│ Spec generated. Press e to edit, g to regenerate, a to approve.    │
│                                                                    │
│ # Project: my-csv-cli                                              │
│                                                                    │
│ ## Epic E-1: CLI scaffold                                          │
│   S-001  bootstrap binary crate + clap parser     [src/main.rs]    │
│   S-002  --pretty flag (--indent N defaults 2)    [src/format.rs]  │
│                                                                    │
│ ## Epic E-2: CSV → JSON conversion                                 │
│   S-003  read stdin / file path                   [src/io.rs]      │
│   S-004  parse CSV via csv crate                  [src/parse.rs]   │
│   S-005  emit JSON via serde_json                 [src/emit.rs]    │
│                                                                    │
│ Sprint 1: S-001, S-002    │ Sprint 2: S-003, S-004, S-005          │
└────────────────────────────────────────────────────────────────────┘
  e edit  │  g regenerate  │  a approve  │  q quit
```

- Press `e` to open `.slave/spec.md` in `$EDITOR` (vi if unset). Tweak titles, acceptance criteria, file globs, dependencies.
- Press `g` and supply feedback like "split S-004 into pure parser + reader" to regenerate.
- Press `a` to approve. State machine transitions to `Planned`. TUI exits cleanly.

### 2. Run to done

```bash
slave run --max-cost 5.00 --parallel 2
```

The TUI re-opens, this time showing the live sprint dashboard:

```
┌ slave · my-csv-cli · Sprint 1/2 · 2 active │ 0/2 done · $0.42/$5 · ⏱ 3m12s ┐
├──────────────────────┬───────────────────────────────────────────────────┤
│ Backlog              │ Active (2)                                         │
│ ▼ Epic: CLI scaffold │ ● S-001 @make    bootstrap binary  attempt 1/3    │
│   ● S-001 (working)  │ ● S-002 @test    --pretty flag     attempt 1/3    │
│   ● S-002 (working)  │ ─────────────────────────────────────────────────│
│ ▶ Epic: CSV → JSON   │ Log tail (selected story: S-001)                  │
│                      │  • Edit src/main.rs (+34 -0)                      │
│                      │  • Bash: cargo build                              │
│                      │  • assistant: "Wiring clap derive parser…"        │
├──────────────────────┴───────────────────────────────────────────────────┤
│ q quit │ p pause │ c RFC │ s skip │ ↑↓ select │ enter inspect │ ?         │
└───────────────────────────────────────────────────────────────────────────┘
```

You can walk away. When the backlog empties, slave runs `@release`, opens a PR via `gh pr create`, and exits cleanly.

### 3. Existing project

```bash
cd /path/to/existing/axum-app
slave init --here --idea "add OpenAPI spec generation from existing route definitions"
```

Slave detects your stack (Cargo + axum), reads `README.md` / `CLAUDE.md` / `AGENTS.md` if present, and instructs `@architect` to **respect existing patterns** — no framework swaps unless you ask. Otherwise the flow is identical to greenfield.

### 4. Resume after a crash / SIGINT / power loss

```bash
slave resume
```

`.slave/progress.json` is fsynced after every transition, so resume picks up at the exact mid-story stage you stopped at.

---

## Command reference

```
slave init    [--here|--new <dir>] [--idea <string>] [--runtime claude|opencode|sdk] [--no-tui]
slave run     [--max-cost <usd>] [--max-attempts <n>] [--parallel <n>] [--runtime ...] [--no-tui]
slave serve   --protocol stdio-jsonrpc                # used by slash-command hosts
slave resume                                          # alias for `run` after pause/crash
slave status                                          # one-shot snapshot of current state
slave pause                                           # signal running slave to pause
slave rfc list | show <id> | resolve <id>             # manage human-review blockers
slave projects list | add <path> | remove <path>      # cross-project registry
slave history [--project <path>]                      # past runs from ~/.local/share/slave/history.db
slave agents  list | show <name> | edit <name>        # inspect / customise agent prompts
slave spec    edit | validate | regenerate            # manage .slave/spec.md
slave clean   [--worktrees | --logs | --all]          # clean per-project transient state
slave doctor  [--fix]                                  # health check; also validates each runtime
slave --version
slave --help
```

### Common flags

| Flag | Default | Meaning |
|---|---|---|
| `--runtime claude\|opencode\|sdk` | autodetect | which LLM adapter to use |
| `--max-cost <usd>` | from config (`25.00`) | hard budget cap for this run; mid-call enforcement |
| `--max-attempts <n>` | from config (`3`) | retry count per story before escalating to RFC |
| `--parallel <n>` | from config (`3`) | concurrent in-flight stories per sprint |
| `--no-tui` | off | fall back to streaming colored log lines (good for CI / ssh) |
| `--idea <string>` | (prompt) | provide the idea inline; otherwise an editor opens |

### Runtime selection precedence

```
--runtime CLI flag
   > SLAVE_RUNTIME env var
   > ~/.config/slave/config.toml `[runtime].kind`
   > autodetect (claude > opencode > error if neither + no SDK)
```

---

## Integration: Claude Code slash command

### Install the slash command

Done automatically by `install.sh` if `~/.claude/` exists. Manual install:

```bash
mkdir -p ~/.claude/commands
cp /path/to/im-a-slave/assets/commands/claude-code/slave.md ~/.claude/commands/slave.md
```

### Usage

Open Claude Code in your project, then type:

```
> /slave doctor
```

Expected output (rendered by the host session as it parses slave's directives):

```
✓ slave 0.0.1  protocol v1
✓ claude CLI 2.1.150 detected (runner-claude available)
✓ opencode CLI 1.15.10 detected (runner-opencode available)
✓ git 2.42.0
✓ gh 2.40.0
✓ 10 agents loaded (project: 0, user: 0, baked-in: 10)
✓ host: claude-code 2.1.150 — max_concurrent_agents=3
```

To kick off a new project:

```
> /slave init "build a tiny csv-to-json CLI"
```

What happens under the hood:
1. The slash command runs `slave serve --protocol stdio-jsonrpc --subcommand "init build a tiny csv-to-json CLI"`.
2. Slave emits `Directive::Hello`, the host replies `Event::Hello`.
3. Slave emits `Directive::RunAgent { agent_name: "architect", ... }`.
4. **The host invokes its native Task tool** with the supplied prompt, allowed tools, and cwd. The Task subagent inherits all your MCP servers, skills, sub-agents, hooks, and permission rules.
5. When the Task returns, the host replies `Event::AgentComplete`, slave proceeds to `@sprint-planner`, then emits `Directive::PromptUser` to ask you to approve the spec.
6. The host renders the prompt via its `AskUserQuestion` tool. Your reply flows back as `Event::UserResponse`.
7. The session ends with `Directive::Done { pr_url, branch }`.

To run a sprint:

```
> /slave run --parallel 2
```

The host fans out multiple `RunAgent` directives in parallel, each becoming a parallel `Task` invocation in one assistant turn. Verify commands (`cargo test`, etc.) are dispatched via `Directive::RunVerify` and run by the host's Bash tool. Persistence still goes to `.slave/progress.json` — if you `/clear` mid-run and lose the session, a later `slave resume` from the CLI continues exactly where the slash command stopped.

### Why use the slash command instead of the standalone CLI?

- You've configured Claude Code with MCP servers (Linear, GitHub, Stripe, …) and want agents to use them.
- You've installed skills (e.g. `everything-claude-code:django-patterns`) and want the `@make` agent to consult them.
- You have sub-agents (`code-reviewer`, `security-reviewer`) and want them invoked automatically.
- Your hooks (lint, test, gateguard) should apply to slave's edits — they will, because the edits run in the host session.

---

## Integration: OpenCode slash command

Identical flow to Claude Code, just installed under OpenCode's commands dir.

### Install

```bash
mkdir -p ~/.config/opencode/commands
cp /path/to/im-a-slave/assets/commands/opencode/slave.md ~/.config/opencode/commands/slave.md
```

### Usage

```
> /slave doctor
> /slave init "build a tiny csv-to-json CLI"
> /slave run
```

Same wire protocol (`slave-protocol` v1), same `slave serve` binary, different host-side Task / Bash invocations under the hood.

---

## Integration: Standalone CLI

The simplest mode. Slave manages everything itself, including the LLM subprocess.

```bash
slave init --idea "build a tiny csv-to-json CLI"
slave run --max-cost 5.00 --parallel 2
```

By default `slave run` uses `runner-claude` (shells out to `claude -p` per agent). To use OpenCode:

```bash
slave run --runtime opencode
```

To use direct Anthropic API:

```bash
export ANTHROPIC_API_KEY=sk-ant-...
slave run --runtime sdk
```

**Standalone CLI trade-off:** the `claude -p` subprocesses slave spawns get a fresh Claude Code config — they do NOT inherit MCP / skills / sub-agents from any host session. If you want those, use the slash command integration.

### Running in CI

```yaml
# .github/workflows/slave-nightly.yml
- name: slave nightly
  env:
    ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}
  run: |
    slave init --idea "$(cat .github/idea.txt)" --no-tui --runtime sdk
    slave run --no-tui --max-cost 10.00 --parallel 4
```

`--no-tui` falls back to streaming colored log lines suitable for CI logs.

---

## Integration: Library / Anthropic SDK / headless

Embed slave in your own Rust application:

```toml
[dependencies]
slave-core         = "0.0.1"
slave-persist      = "0.0.1"
slave-orchestrator = "0.0.1"
slave-runner       = { version = "0.0.1", default-features = false, features = ["runner-sdk"] }
```

```rust
use slave_core::{Budget, Spec};
use slave_orchestrator::Orchestrator;
use slave_runner::{build_runner, RuntimeConfig, RuntimeKind};
use rust_decimal::Decimal;
use std::str::FromStr;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let spec: Spec = serde_json::from_str(include_str!("my-spec.json"))?;
    let runner = build_runner(&RuntimeConfig {
        kind: RuntimeKind::AnthropicSdk,
        api_key: std::env::var("ANTHROPIC_API_KEY").ok(),
        model: "claude-sonnet-4-6".into(),
        ..Default::default()
    })?;
    let mut orch = Orchestrator::new("./project", spec, runner)
        .with_budget(Budget::new(Decimal::from_str("10.00")?))
        .with_parallel(3);
    orch.run_to_done().await?;
    Ok(())
}
```

**SDK runtime limitations**: `runner-sdk` calls the Anthropic API directly with a fixed set of tools (`Bash`, `Read`, `Write`, `Edit`, `Grep`, `Glob`). MCP servers, Claude Code skills, and sub-agents are NOT available — those are CLI-only features. Use this mode when you need zero external dependencies (e.g. Docker, serverless) and can live without those affordances.

---

## Configuration

### Global config (`~/.config/slave/config.toml`)

```toml
[claude]
bin           = "/Users/you/.local/bin/claude"   # autodetected via `which`
default_model = "claude-sonnet-4-6"
max_turns     = 25

[opencode]
bin           = "/Users/you/.opencode/bin/opencode"
default_model = "claude-sonnet-4-6"
max_turns     = 25

[runtime]
kind = "claude"               # claude | opencode | sdk — default when --runtime not passed

[budget]
default_usd   = "25.00"       # default --max-cost
soft_warn_pct = 70            # TUI flashes a banner at 70% spent
hard_kill_pct = 100           # at 100%, finish current agent then Paused{BudgetExceeded}

[project_defaults]
max_attempts = 3              # retries per story before RFC
sprint_size  = 5              # target stories per sprint (advisory for @sprint-planner)
parallel     = 3              # default --parallel

[ui]
theme = "auto"                # auto | dark | light
fps   = 30
```

### Per-project config (`<project>/.slave/verify.toml`, optional)

Overrides the polyglot detector if your project has unusual test commands.

```toml
[verify]
cmd  = "bash"
args = ["scripts/ci.sh"]
env  = { CI = "1" }
```

### Environment variables

| Variable | Effect |
|---|---|
| `SLAVE_RUNTIME` | overrides `[runtime].kind` (e.g. `SLAVE_RUNTIME=opencode`) |
| `ANTHROPIC_API_KEY` | required for `runner-sdk` |
| `SLAVE_CONFIG_DIR` | overrides `~/.config/slave` lookup |
| `SLAVE_DATA_DIR` | overrides `~/.local/share/slave` lookup |
| `RUST_LOG` | tracing filter (`slave=debug,slave_runner=trace`) |
| `EDITOR` | invoked by `slave spec edit`, plan-review mode |

---

## Agents — how prompts work, how to override them

Each agent is a markdown file with TOML frontmatter:

```markdown
---
name = "test"
description = "Writes failing tests first. Cannot edit src/."
allowed_tools = ["Read", "Write", "Edit", "Bash(cargo test*)", "Grep", "Glob"]
edit_allowlist = ["tests/**", "**/*_test.*", "**/test_*.py"]
input_schema  = "story-spec.json"
output_schema = "test-plan.json"
max_retries = 2
timeout_seconds = 600
soft_budget_usd = 0.50
---
You are the @test agent in an autonomous SCRUM pipeline.

Story: {{ story.title }}
Acceptance criteria:
{% for ac in story.acceptance %}- {{ ac }}
{% endfor %}

Files you may touch: {{ edit_allowlist | join(", ") }}
Detected stack: {{ stack.language }} / {{ stack.test_framework }}

Write failing tests that fully cover the acceptance criteria. Return JSON:
{ "test_files": [...], "expected_failures": [...], "notes": "..." }
```

### Override precedence (highest wins)

```
<project>/.slave/agents/<name>.md       # per-project override (commit to your repo)
   > ~/.config/slave/agents/<name>.md   # per-user override
      > baked-in default                # compiled into the binary via include_str!
```

### Customise an agent

```bash
slave agents show test          # print the active definition
slave agents edit test          # opens $EDITOR on the project-local copy, creating it if absent
```

After editing, slave re-renders the prompt on the next agent invocation — no restart needed.

### List built-in agents

| Agent | Job |
|---|---|
| `architect` | initial tech architecture brief; respects existing repo when not greenfield |
| `sprint-planner` | breaks epics into sprints with `files_to_touch`, `acceptance`, `depends_on` |
| `check` | pre-implementation review for bugs / security holes / missing edge cases |
| `simplify` | pre-implementation review for unnecessary complexity |
| `test` | writes failing tests first (TDD), can only edit test files |
| `make` | implements code against tests, can only edit `files_to_touch` |
| `guard` | post-hoc enforcer: rejects diffs outside `files_to_touch` |
| `commit` | writes a conventional commit message and commits |
| `retro` | sprint retrospective — velocity, blockers, recommendations |
| `release` | release notes for the sprint's commits |

---

## State, persistence, and crash recovery

Every state transition is written to `<project>/.slave/progress.json` via a tmp-file + fsync + rename + dir-fsync pattern (see `slave-persist::write_atomic`). The file carries:

```json
{
  "schema_version": 1,
  "run_id": "01933e2c-...",
  "state": {
    "kind": "sprint_running",
    "sprint_idx": 1,
    "active": [
      {"story_id":"S-3","stage":{"stage":"implementing"},"attempt":2,"worktree":".slave/worktrees/01-S-3","started_at":"2026-05-26T14:25:00Z","last_event_at":"2026-05-26T14:31:42Z"}
    ],
    "completed": ["S-1","S-2"]
  },
  "spec_hash": "blake3:ef3a7c…",
  "budget": {"spent_usd":"1.23","cap_usd":"25.00","soft_warn_pct":70},
  "updated_at": "2026-05-26T14:31:42Z"
}
```

### What this gives you

- **Resume from any crash** — `slave resume` reads `progress.json`, reconciles the on-disk git worktrees against `git worktree list`, and continues.
- **Spec-drift detection** — if you edit `spec.md` mid-run, the blake3 hash mismatch triggers `Paused { reason: SpecChanged }` and asks you what to do.
- **Concurrent-run protection** — `.slave/.lock` is an exclusive flock; second `slave run` on the same project reports the holder's pid and refuses.
- **Schema-versioned** — `schema_version` increments on breaking changes; old progress files are auto-migrated or fail with a clear error.

### Manual recovery commands

```bash
slave status                  # print current state without modifying anything
slave doctor --fix            # `git worktree prune`, lockfile cleanup, schema sanity check
slave clean --worktrees       # remove .slave/worktrees/ (state machine continues from progress.json)
slave clean --all             # nuke .slave/ entirely; equivalent to a fresh `slave init`
```

---

## Verify presets (polyglot)

`slave-verify` runs the real toolchain after every implementation attempt. **Never trusts agent claims.** Stack detection happens on `slave init`:

| Detected marker | Stack | Default verify |
|---|---|---|
| `Cargo.toml` | Rust | `cargo build && cargo test && cargo clippy -- -D warnings` |
| `package.json` + `pnpm-lock.yaml` | pnpm | `pnpm install && pnpm test && pnpm run build && pnpm run lint` |
| `package.json` + `package-lock.json` | npm | `npm install && npm test && npm run build && npm run lint` |
| `pyproject.toml` (poetry) | Python | `poetry install && poetry run pytest && poetry run ruff check` |
| `requirements.txt` | pip | `pip install -r requirements.txt && pytest && ruff check` |
| `go.mod` | Go | `go build ./... && go test ./... && go vet ./...` |
| `build.gradle.kts` | Kotlin/Gradle | `./gradlew build test` |
| `pom.xml` | Java/Maven | `mvn verify` |
| `Gemfile` | Ruby | `bundle install && bundle exec rspec` |

Override per-project via `.slave/verify.toml` (see [Configuration](#configuration)).

---

## Troubleshooting — `slave doctor`

```bash
slave doctor
```

Sample healthy output:

```
slave 0.0.1  (protocol v1)

Runtimes:
  ✓ claude CLI 2.1.150            at /Users/you/.local/bin/claude
  ✓ opencode CLI 1.15.10           at /Users/you/.opencode/bin/opencode
  ✓ Anthropic SDK feature compiled  (ANTHROPIC_API_KEY set)

Tooling:
  ✓ git 2.42.0
  ✓ gh 2.40.0  (authenticated as @you)

Agent registry:
  ✓ 10 baked-in agents
  ✓ 0 user overrides
  ✓ 0 project overrides
  ✓ all schemas validate

Host integrations:
  ✓ Claude Code slash command installed (~/.claude/commands/slave.md)
  ✓ OpenCode slash command installed (~/.config/opencode/commands/slave.md)

State:
  ✓ ~/.config/slave/config.toml exists
  ✓ ~/.local/share/slave/history.db opens (0 projects tracked)
```

Common issues:

| Symptom | Fix |
|---|---|
| `runner-claude unavailable` | `claude` CLI missing — install Claude Code, or set `[claude].bin` in config |
| `runner-sdk: ANTHROPIC_API_KEY not set` | export the key, or pick a different `--runtime` |
| `JSON-RPC version mismatch` | reinstall slave so binary and slash-command markdown are from the same version |
| `already locked by pid <N>` | another `slave run` is in flight; check `ps -p <N>` |
| `spec hash mismatch — paused` | you edited `spec.md` mid-run; `slave spec validate` then `slave resume` |
| `partial git worktree state` | `slave doctor --fix` runs `git worktree prune` and reconciles |

---

## Development setup

```bash
git clone https://github.com/<your-org>/im-a-slave
cd im-a-slave
cargo test --workspace               # currently 51 tests across 3 built crates
cargo check --workspace               # full type-check including all stubs
cargo clippy --workspace -- -D warnings
cargo fmt --all -- --check
```

### Workspace conventions

- **One crate per concern.** `slave-core` is pure types + zero IO; never add `tokio` to it. `slave-runner` is the ONLY module that spawns external LLM processes.
- **`thiserror` in libraries, `anyhow` in `slave-cli`.** Errors propagate as typed variants until they reach the binary boundary.
- **Tests live next to code.** Unit tests in `#[cfg(test)] mod tests {}`. Integration tests in `crates/<name>/tests/*.rs`.
- **No unsafe** without an `// SAFETY:` comment justifying it.
- **`MockRunner`** is the linchpin of CI — every test that touches the orchestrator uses it to avoid API spend.

### Running a single crate's tests

```bash
cargo test -p slave-core
cargo test -p slave-protocol -- --test-threads 1   # if you ever add stdio integration tests
```

### Building with subset of runtimes (for faster iteration)

```bash
cargo build -p slave-cli --no-default-features --features runner-claude
```

---

## Roadmap

Tracked at `~/.claude/plans/spawn-a-team-of-keen-hennessy.md`. Current order:

1. ✅ `slave-core` — state machine + DAG + types (19 tests)
2. ✅ `slave-persist` — atomic writes + paths + lock + sqlite (11 tests)
3. ✅ `slave-protocol` — Directive + Event + NDJSON helpers (21 tests)
4. 🚧 `slave-runner` — MockRunner → ClaudeCliRunner → OpenCodeRunner → HostRpcRunner → AnthropicSdkRunner
5. 🚧 `slave-agents` — registry + minijinja + JSON schema + 10 default prompts
6. 🚧 `slave-vcs` — worktree + diff + serialized merge
7. 🚧 `slave-verify` — Cargo preset first, then Node/Python/Go/Java/Ruby
8. 🚧 `slave-orchestrator` — sequential loop → parallel scheduler → `serve` handler
9. 🚧 `slave-cli` — clap surface, then read-only TUI, then interactive keybindings
10. 🚧 Slash-command markdown files (Claude Code + OpenCode)
11. 🚧 `slave doctor`
12. 🚧 Existing-project `init` + remaining language presets

---

## FAQ

**Q: Will this work without Claude Code installed?**
Yes, if you build with `runner-opencode` or `runner-sdk` and configure accordingly. Default install pulls in all three so you can switch at runtime.

**Q: Can it modify a project without git?**
No — slave requires git for worktree-based isolation. `slave init` will offer to `git init` if your project isn't a repo.

**Q: How much does a typical run cost?**
A small project (10–15 stories) on Claude Sonnet 4 typically lands in the $2–$8 range; large projects with many retries can hit $25+. The `--max-cost` flag is a hard cap.

**Q: Why the name "slave"?**
Working-title from the directory name `im-a-slave`. Documented in the plan as a risk for shared/work environments; rename pre-release by editing `crates/slave-cli/Cargo.toml`'s `[[bin]] name = "..."`.

**Q: How is this different from Aider, Cursor, sweep.dev, Devin, etc?**
- Open-source, runs locally, no SaaS subscription.
- Explicit SCRUM artifacts (epics, sprints, stories, retros, releases) committed to your repo as `.slave/spec.md` — auditable, editable, version-controlled.
- Parallel story execution via git worktrees with file-overlap conflict detection.
- One human gate at the start; otherwise hands-off until PR.
- Three deployment surfaces from one Rust binary (CLI + Claude Code slash command + OpenCode slash command + library).

**Q: Can I review changes before each commit?**
Today: no — slave commits atomically per story. You review the resulting PR. Roadmap item: a `--interactive-commit` flag that gates each commit on `Directive::PromptUser`.

**Q: What happens to the budget on a crash?**
`budget.json` is fsynced alongside `progress.json` on every transition. Spent total survives kills; `slave resume` continues with the same cap and the same remaining balance.

**Q: Does the slash-command mode really retain my MCP / skills / sub-agents?**
Yes — that's the entire design point of the `slave serve` JSON-RPC architecture. Every `RunAgent` directive is dispatched via the host session's native `Task` tool, which inherits the session's full configuration. The standalone CLI mode does NOT (it spawns isolated `claude -p` subprocesses).

---

## License

MIT OR Apache-2.0 — see `LICENSE-MIT` and `LICENSE-APACHE`.
