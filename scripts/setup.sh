#!/usr/bin/env bash
# Sets up AgentSuite on this computer (macOS, Linux) from a clone of the code repo. Safe to run
# again. Windows: scripts/setup.ps1.
#
#   scripts/setup.sh [--claude-desktop] [--claude-code] [--brain-repo URL] [--config-path FILE]
#
#   --claude-desktop    add agentsuite to Claude Desktop's claude_desktop_config.json (backed up first)
#   --claude-code       register agentsuite with Claude Code (user scope)
#   --brain-repo URL    sync the brain with your private data repo (agentsuited sync --repo URL)
#   --config-path FILE  Claude Desktop config to edit instead of the usual one (for testing)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
desktop=0 code=0 repo="" config=""
while [ $# -gt 0 ]; do
  case "$1" in
    --claude-desktop) desktop=1 ;;
    --claude-code) code=1 ;;
    --brain-repo) repo="${2:?--brain-repo needs a URL}"; shift ;;
    --config-path) config="${2:?--config-path needs a file}"; shift ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "setup: unknown argument '$1' (see --help)" >&2; exit 2 ;;
  esac
  shift
done
summary=()

fail() {
  echo "setup: $1" >&2
  echo "fix: $2" >&2
  exit 1
}

# Rust. rustup may have just installed it without this shell's PATH knowing yet.
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
if ! command -v cargo >/dev/null && [ -x "$cargo_home/bin/cargo" ]; then PATH="$cargo_home/bin:$PATH"; fi
command -v cargo >/dev/null || fail "Rust (cargo) is not installed." \
  "install it with rustup (https://rustup.rs), plus a C compiler (Xcode Command Line Tools on macOS, gcc or clang on Linux); open a new terminal and run this script again."
bin="${CARGO_INSTALL_ROOT:-$cargo_home}/bin"

# Stopped so that the next MCP connection starts the new version. Phase 1 builds have no `stop`.
if [ -x "$bin/agentsuited" ]; then "$bin/agentsuited" stop || pkill -x agentsuited || true; fi
for crate in daemon shim cli; do
  cargo install --locked --path "$root/crates/$crate" || fail "cargo install --path crates/$crate failed" "read the cargo error above, then run this script again"
done
summary+=("installed agentsuited, agentsuite-mcp and agentsuite (the CLI) in $bin")

if [ "$desktop" = 1 ]; then
  if [ -z "$config" ]; then
    case "$(uname -s)" in
      Darwin) config="$HOME/Library/Application Support/Claude/claude_desktop_config.json" ;;
      *) config="$HOME/.config/Claude/claude_desktop_config.json" ;;
    esac
  fi
  command -v python3 >/dev/null || fail "python3 is needed to edit $config" \
    "install python3, or add {\"mcpServers\":{\"agentsuite\":{\"command\":\"$bin/agentsuite-mcp\"}}} to it yourself"
  # Adds mcpServers.agentsuite, keeping everything else in the file; backs it up first.
  line="$(python3 - "$config" "$bin/agentsuite-mcp" <<'PY'
import json, os, shutil, sys, time
path, command = sys.argv[1], sys.argv[2]
config = {}
if os.path.exists(path):
    with open(path, encoding="utf-8") as f:
        text = f.read()
    if text.strip():
        try:
            config = json.loads(text)
        except ValueError as e:
            sys.exit(f"setup: {path} is not valid JSON ({e})\nfix: fix the file (or move it away), then run this script again")
servers = config.setdefault("mcpServers", {})
if (servers.get("agentsuite") or {}).get("command") == command:
    print(f"{path} already has agentsuite")
    sys.exit(0)
servers["agentsuite"] = {"command": command}
note = ""
if os.path.exists(path):
    backup = f"{path}.bak-{time.strftime('%Y%m%d-%H%M%S')}"
    shutil.copy2(path, backup)
    note = f" (backup: {backup})"
else:
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
with open(path, "w", encoding="utf-8") as f:
    json.dump(config, f, indent=2, ensure_ascii=False)
    f.write("\n")
print(f"added agentsuite to {path}{note}")
PY
)"
  summary+=("Claude Desktop: $line")
fi

if [ "$code" = 1 ]; then
  if ! command -v claude >/dev/null; then
    summary+=("Claude Code: skipped, claude is not on PATH (install Claude Code, then run this again with --claude-code)")
  elif claude mcp get agentsuite >/dev/null 2>&1; then
    summary+=("Claude Code: agentsuite is already registered")
  else
    claude mcp add --scope user agentsuite -- agentsuite-mcp || fail "claude mcp add failed" "run: claude mcp add --scope user agentsuite -- agentsuite-mcp"
    summary+=("Claude Code: registered agentsuite (user scope)")
  fi
fi

if [ -n "$repo" ]; then
  "$bin/agentsuited" sync --repo "$repo" || fail "agentsuited sync did not finish" "follow its fix line above, then run this script again"
  summary+=("brain: synced with $repo")
fi

echo
echo "AgentSuite setup:"
printf '  - %s\n' "${summary[@]}"
if [ "$desktop" = 1 ]; then echo "Restart Claude Desktop to load AgentSuite."; fi
