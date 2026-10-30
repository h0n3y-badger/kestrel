#!/usr/bin/env bash
# Build the kestrel-patched Ollama v0.40.11 Go binary.
#
# - exports a pristine v0.40.11 tree from a local ollama git checkout
#   (default ~/clones/ollama; it is only read via `git archive`),
# - applies ollama-0.40.11-kestrel.patch,
# - optionally runs the tests of the touched packages (--test),
# - builds to $PREFIX/bin/ollama (default ~/.local/opt/ollama-kestrel) and
#   symlinks $PREFIX/lib/ollama -> /usr/lib/ollama so the binary uses the
#   llama-server + CUDA/ROCm/Vulkan backends of the installed ollama package.
#
# The patched binary only matches the runners from ollama 0.40.11. After a
# pacman upgrade of ollama, rebuild against the new tag (and re-port the patch).
#
# Usage: build-ollama.sh [--test] [--src DIR] [--prefix DIR]
set -euo pipefail

TAG=v0.40.11
VERSION=0.40.11
SRC="$HOME/clones/ollama"
PREFIX="$HOME/.local/opt/ollama-kestrel"
RUN_TESTS=0
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PATCH="$HERE/ollama-0.40.11-kestrel.patch"

while [[ $# -gt 0 ]]; do
	case "$1" in
	--test) RUN_TESTS=1 ;;
	--src) SRC="$2"; shift ;;
	--prefix) PREFIX="$2"; shift ;;
	-h | --help) sed -n '2,17p' "$0"; exit 0 ;;
	*) echo "unknown argument: $1" >&2; exit 2 ;;
	esac
	shift
done

command -v go >/dev/null || { echo "go not found (pacman -S go)" >&2; exit 1; }
git -C "$SRC" rev-parse -q --verify "refs/tags/$TAG" >/dev/null ||
	{ echo "$SRC has no tag $TAG (git -C $SRC fetch --tags)" >&2; exit 1; }

installed="$(pacman -Q ollama 2>/dev/null | awk '{print $2}' || true)"
if [[ -n "$installed" && "${installed%%-*}" != "$VERSION" ]]; then
	echo "WARNING: installed ollama package is $installed, this build targets $VERSION;" >&2
	echo "         its /usr/lib/ollama runners may not match. Re-port the patch." >&2
fi

BUILD="$(mktemp -d "${TMPDIR:-/tmp}/ollama-kestrel-build.XXXXXX")"
trap 'rm -rf "$BUILD"' EXIT

echo ">> exporting $TAG from $SRC"
git -C "$SRC" archive "$TAG" | tar -x -C "$BUILD"

echo ">> applying $(basename "$PATCH")"
(cd "$BUILD" && git apply --whitespace=nowarn "$PATCH")

if [[ $RUN_TESTS -eq 1 ]]; then
	echo ">> go test (touched packages)"
	(cd "$BUILD" && CGO_ENABLED=1 go test ./api/ ./discover/ ./envconfig/ ./llm/ ./parser/ ./server/)
fi

echo ">> building $PREFIX/bin/ollama"
mkdir -p "$PREFIX/bin" "$PREFIX/lib"
(
	cd "$BUILD"
	CGO_ENABLED=1 go build -trimpath -buildmode=pie \
		-ldflags "-s -w -X=github.com/ollama/ollama/version.Version=$VERSION -X=github.com/ollama/ollama/server.mode=release" \
		-o "$PREFIX/bin/ollama.new" .
)
mv -f "$PREFIX/bin/ollama.new" "$PREFIX/bin/ollama"
ln -sfn /usr/lib/ollama "$PREFIX/lib/ollama"

"$PREFIX/bin/ollama" --version 2>/dev/null | grep -q "$VERSION" ||
	{ echo "version check failed" >&2; exit 1; }
echo ">> done: $PREFIX/bin/ollama ($("$PREFIX/bin/ollama" --version 2>&1 | tail -1))"
