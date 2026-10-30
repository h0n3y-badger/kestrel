#!/bin/sh
# Refresh the bench server's model store as a btrfs reflink copy of the system
# store (no extra disk used). Skips in-progress "-partial" pull fragments.
set -eu
: "${BENCH_MODELS:=$HOME/.local/share/kestrel-bench/models}"
rm -rf "$BENCH_MODELS"
mkdir -p "$BENCH_MODELS/blobs"
for f in /var/lib/ollama/blobs/sha256-*; do
	case "$f" in *-partial*) continue ;; esac
	cp --reflink=always "$f" "$BENCH_MODELS/blobs/"
done
cp -a --reflink=always /var/lib/ollama/manifests "$BENCH_MODELS/"
