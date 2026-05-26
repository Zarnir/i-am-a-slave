#!/usr/bin/env bash
# slave installer — builds the binary, drops it on PATH, seeds global config,
# and installs `/slave` slash commands for any detected host CLIs.
#
# One-liner usage:
#   curl -fsSL https://raw.githubusercontent.com/<user>/im-a-slave/main/install.sh | bash
set -euo pipefail

# Resolve the directory holding this script so paths work whether the user runs
# it from the repo root or pipes it through bash from curl (in which case the
# `assets/` reads below will fail loudly — that is intentional).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
cd "$SCRIPT_DIR"

# 1. Build binary with all runner adapters compiled in.
cargo install --path crates/slave-cli --bin slave --features all-runners --force

# 2. Symlink to ~/.local/bin so the user's PATH picks it up without touching
#    ~/.cargo/bin directly (some users keep that out of PATH).
mkdir -p "$HOME/.local/bin"
ln -sf "$HOME/.cargo/bin/slave" "$HOME/.local/bin/slave"

# 3. Global config + default agent prompts.
CFG="${XDG_CONFIG_HOME:-$HOME/.config}/slave"
mkdir -p "$CFG/agents/schemas"
[ -f "$CFG/config.toml" ] || cp assets/config.default.toml "$CFG/config.toml"
cp -n assets/agents/*.md           "$CFG/agents/"          || true
cp -n assets/agents/schemas/*.json "$CFG/agents/schemas/"  || true

# 4. Slash commands for installed host CLIs. The asset files are produced by
#    M12; until then we silently skip if they are absent.
if [ -d "$HOME/.claude" ]; then
  mkdir -p "$HOME/.claude/commands"
  if [ -f assets/commands/claude-code/slave.md ]; then
    cp assets/commands/claude-code/slave.md "$HOME/.claude/commands/slave.md"
    echo "Installed /slave for Claude Code"
  fi
fi
if command -v opencode >/dev/null 2>&1; then
  OC_CMD_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/opencode/commands"
  mkdir -p "$OC_CMD_DIR"
  if [ -f assets/commands/opencode/slave.md ]; then
    cp assets/commands/opencode/slave.md "$OC_CMD_DIR/slave.md"
    echo "Installed /slave for OpenCode"
  fi
fi

# 5. Soft warnings for missing runtimes so `slave doctor` later has less to
#    complain about — these are advisory, never fatal.
command -v claude   >/dev/null 2>&1 || echo "NOTE: 'claude' CLI not on PATH — runner-claude unavailable."
command -v opencode >/dev/null 2>&1 || echo "NOTE: 'opencode' CLI not on PATH — runner-opencode unavailable."
[ -n "${ANTHROPIC_API_KEY:-}" ]     || echo "NOTE: ANTHROPIC_API_KEY not set — runner-sdk unavailable."

echo
echo "slave installed. Run 'slave doctor' to verify all detected runtimes."
