#!/bin/sh
# Build basalt (https://github.com/jesdga95/basalt, MIT) and install it where
# Kestrel's basalt backend finds it: ~/.local/opt/basalt-kestrel. No root needed.
#
#   packaging/install-basalt.sh                      clone the pinned revision, build every model, install
#   packaging/install-basalt.sh --models qwen4exp    build only these engines (faster; comma-separated)
#   packaging/install-basalt.sh --src DIR            build an existing checkout as it is (no git changes)
#
# Needs: an NVIDIA Blackwell GPU (sm_120/121), driver R580+, the CUDA 13 toolkit
# (nvcc), CMake 3.30+, Ninja, GCC 13+, git and uv. The layout is basalt's own
# release archive (tools/package_release.py) plus the .venv `uv sync` makes.
# Kestrel then runs `bin/basalt serve` itself; see docs/basalt.md.
set -eu

# The basalt revision this Kestrel was tested with.
BASALT_REV=e731d3df6d17abd212903d764bbfc0074115124f
BASALT_REPO=https://github.com/jesdga95/basalt

models=all
src=
while [ $# -gt 0 ]; do
	case "$1" in
		--models) models="$2"; shift 2 ;;
		--src) src="$2"; shift 2 ;;
		-h|--help) sed -n '2,12p' "$0"; exit 0 ;;
		*) echo "unknown option: $1" >&2; exit 2 ;;
	esac
done

dest="${BASALT_DEST:-$HOME/.local/opt/basalt-kestrel}"
case "$dest" in
	/*/*) ;;
	*) echo "BASALT_DEST must be an absolute path below a folder: $dest" >&2; exit 2 ;;
esac

for tool in cmake ninja git uv python3; do
	command -v "$tool" >/dev/null 2>&1 || { echo "missing: $tool" >&2; exit 1; }
done
if ! command -v nvcc >/dev/null 2>&1; then
	for d in /opt/cuda/bin /usr/local/cuda/bin; do
		[ -x "$d/nvcc" ] && PATH="$d:$PATH" && export PATH && break
	done
fi
command -v nvcc >/dev/null 2>&1 || { echo "missing: nvcc (the CUDA 13 toolkit)" >&2; exit 1; }

if [ -z "$src" ]; then
	src="${XDG_CACHE_HOME:-$HOME/.cache}/kestrel/basalt-src"
	if [ ! -d "$src/.git" ]; then
		mkdir -p "$(dirname "$src")"
		git clone --filter=blob:none "$BASALT_REPO" "$src"
	fi
	git -C "$src" fetch --quiet origin "$BASALT_REV" 2>/dev/null || git -C "$src" fetch --quiet origin
	git -C "$src" -c advice.detachedHead=false checkout --quiet "$BASALT_REV"
else
	src=$(cd "$src" && pwd)
	head=$(git -C "$src" rev-parse HEAD 2>/dev/null || echo unknown)
	[ "$head" = "$BASALT_REV" ] || echo "note: $src is at $head; Kestrel was tested with $BASALT_REV"
fi

case "$(uname -m)" in
	x86_64) platform=linux-x64 ;;
	aarch64) platform=linux-arm64 ;;
	*) echo "basalt builds for x86-64 and Arm64 Linux only" >&2; exit 1 ;;
esac
version=$(sed -n 's/^project(basalt VERSION \([0-9.]*\).*/\1/p' "$src/CMakeLists.txt")
[ -n "$version" ] || { echo "cannot read basalt's version from $src/CMakeLists.txt" >&2; exit 1; }

echo "building basalt $version ($models) in $src/build"
# The source tree's own .venv is not needed: the install gets its own.
(cd "$src" && cmake --preset release -DBASALT_MODELS="$models" -DBASALT_PYTHON_ENV=OFF -DBUILD_TESTING=OFF >/dev/null)
(cd "$src" && cmake --build --preset release)

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
archive=$(python3 -I "$src/tools/package_release.py" --tag "v$version" --platform "$platform" --root "$src" --out "$work")
mkdir "$work/x"
tar -xzf "$archive" -C "$work/x"
top="$work/x/basalt-v$version-$platform"
[ -x "$top/bin/basalt" ] || { echo "the package has no bin/basalt" >&2; exit 1; }
echo "$BASALT_REV" > "$top/REVISION"

# Swap it in; the previous install stays as $dest.prev until the next install.
mkdir -p "$(dirname "$dest")"
if [ -e "$dest" ]; then
	[ -e "$dest.prev" ] && rm -rf -- "$dest.prev"
	mv -- "$dest" "$dest.prev"
fi
mv -- "$top" "$dest"
echo "making the server's Python environment (uv sync)"
(cd "$dest" && uv sync --locked --quiet)
"$dest/bin/basalt" doctor || true
cat <<EOF

installed basalt $version to $dest${models:+ (engines: $models)}
In Kestrel: Settings → Backend → Basalt → "Kestrel runs basalt". Models are the
.basalt files in Kestrel's models folder and the Hugging Face cache, e.g.
  hf download jesdga/Qwen4-35B-A3B-Basalt Qwen4-35B-A3B-NVFP4.basalt
EOF
