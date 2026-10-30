#!/bin/sh
# Restart the private bench server: restart-bench.sh [VAR=value ...]
# OLLAMA_BIN picks the binary (default /usr/bin/ollama).
# Matches the process by exact name, so it never hits the calling shell.
pkill -u "$(id -u)" -x ollama
while pgrep -u "$(id -u)" -x ollama >/dev/null; do sleep 0.1; done
"$(dirname "$0")/serve-bench.sh" "$@" &
for _ in $(seq 100); do curl -s 127.0.0.1:11435/api/version >/dev/null && exit 0; sleep 0.1; done
echo "bench server did not come up" >&2; exit 1
