#!/bin/sh
# Run a private, unprivileged `ollama serve` on 127.0.0.1:11435 for benchmarking
# server-wide env settings (flash attention, KV cache type, ...) without touching
# the system service. Extra VAR=value arguments are passed through as env.
#
#   serve-bench.sh OLLAMA_FLASH_ATTENTION=1 OLLAMA_KV_CACHE_TYPE=q8_0
#
# OLLAMA_BIN selects the ollama binary (default /usr/bin/ollama).
# The model store is a btrfs reflink copy of /var/lib/ollama (sync-bench-store.sh).
: "${BENCH_MODELS:=$HOME/.local/share/kestrel-bench/models}"
: "${BENCH_LOG:=$HOME/.local/share/kestrel-bench/serve.log}"
: "${OLLAMA_BIN:=/usr/bin/ollama}"
exec env -i HOME="$HOME" PATH=/usr/bin:/bin \
	OLLAMA_HOST=127.0.0.1:11435 OLLAMA_MODELS="$BENCH_MODELS" OLLAMA_NOPRUNE=1 \
	"$@" "$OLLAMA_BIN" serve >>"$BENCH_LOG" 2>&1
