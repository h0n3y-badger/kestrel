#!/bin/sh
# Build and install the standalone kestrel-search binary (MCP server + local
# SearXNG-compatible HTTP service) to ~/.local/bin. No root needed.
#   packaging/install-kestrel-search.sh            build (release) and install
#   packaging/install-kestrel-search.sh --claude   also register it with Claude Code
set -eu
cd "$(dirname "$0")/.."
cargo build --release -p kestrel-search
dest="${XDG_BIN_HOME:-$HOME/.local/bin}"
mkdir -p "$dest"
install -m 755 target/release/kestrel-search "$dest/kestrel-search"
echo "installed $dest/kestrel-search"
case ":$PATH:" in *":$dest:"*) ;; *) echo "note: $dest is not on your PATH" ;; esac
if [ "${1:-}" = "--claude" ]; then
	claude mcp add kestrel-search -- "$dest/kestrel-search" mcp
fi
cat <<EOF

Use it from an MCP client (Claude Code, Claude Desktop, Cursor, Zed, ...):
  claude mcp add kestrel-search -- $dest/kestrel-search mcp
  or JSON: {"mcpServers": {"kestrel-search": {"command": "$dest/kestrel-search", "args": ["mcp"]}}}
As a local search page / SearXNG stand-in:
  kestrel-search serve            # http://127.0.0.1:8484, /search?q=...&format=json
Options live in ~/.config/kestrel-search/config.json (see: kestrel-search --print-config).
EOF
