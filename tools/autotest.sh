#!/bin/sh
# Run UI self-test scenarios in a hidden debug build of Kestrel.
#   tools/autotest.sh [scenario...]     (default: all; llama.cpp backend)
#   KESTREL_AUTOTEST_BACKEND=ollama tools/autotest.sh chat   (same UI on Ollama)
# Scenarios live in ui/src/autotest/index.js. Each run gets a fresh data directory,
# so your own chats, notes and settings are never touched. No window is shown.
set -u
cd "$(dirname "$0")/.."
all="models chat tools memory loop downloads web harness noautoload limits permissions uisec"
[ $# -gt 0 ] || set -- $all
npm --prefix ui run build >/dev/null 2>&1 || { echo "ui build failed"; exit 1; }
cargo build -q -p kestrel --features tauri/custom-protocol || exit 1
cargo build -q -p kestrel-search || exit 1
base=$(mktemp -d "${XDG_CACHE_HOME:-$HOME/.cache}/kestrel-autotest.XXXXXX")
status=0
for sc in "$@"; do
	dir="$base/$sc"
	mkdir -p "$dir/allowed" "$dir/outside"
	KESTREL_AUTOTEST="$sc" KESTREL_DATA_DIR="$dir" KESTREL_AUTOTEST_REPORT="$dir/report.txt" \
		timeout 900 ./target/debug/kestrel >"$dir/app.log" 2>&1
	rc=$?
	echo "== $sc (exit $rc)"
	cat "$dir/report.txt" 2>/dev/null || echo "no report; see $dir/app.log"
	[ $rc -eq 0 ] || status=1
done
echo "reports and logs: $base"
exit $status
