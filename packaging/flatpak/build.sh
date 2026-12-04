#!/bin/sh
# Build (and install for this user) the Kestrel Flatpak.
#
#   packaging/flatpak/build.sh            build + install --user
#   packaging/flatpak/build.sh --bundle   also write kestrel.flatpak, a single file
#                                         others can `flatpak install` (pulls GNOME 51
#                                         from Flathub by itself)
#   packaging/flatpak/build.sh --deps     build only the bundled dependencies
#                                         (llama.cpp, git, ...), cached for later builds
#
# Needs flatpak-builder and the Flathub remote; the GNOME 51 SDK, Rust and
# Node SDK extensions are installed from Flathub automatically when missing.
set -eu

here=$(dirname "$(readlink -f "$0")")
manifest="$here/io.github.h0n3y_badger.Kestrel.yml"
app=io.github.h0n3y_badger.Kestrel
cache=${XDG_CACHE_HOME:-$HOME/.cache}/kestrel-flatpak
mkdir -p "$cache"

bundle=0
deps=0
for a in "$@"; do
    case $a in
        --bundle) bundle=1 ;;
        --deps) deps=1 ;;
        *) echo "unknown option: $a" >&2; exit 2 ;;
    esac
done

# Install only what is missing from every installation: `--install-deps-from`
# would otherwise pull a second copy of the SDK (and the GL drivers) into the
# user installation even when the system one has it.
for ref in org.gnome.Platform//51 org.gnome.Sdk//51 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08 org.freedesktop.Sdk.Extension.node24//26.08; do
    flatpak info "$ref" >/dev/null 2>&1 || flatpak install --user -y --noninteractive flathub "$ref"
done

set -- --user --force-clean --ccache --state-dir="$cache/state"
if [ $deps = 1 ]; then
    exec flatpak-builder "$@" --stop-at=kestrel "$cache/build" "$manifest"
fi
if [ $bundle = 1 ]; then
    flatpak-builder "$@" --repo="$cache/repo" --install "$cache/build" "$manifest"
    flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
        "$cache/repo" "$here/kestrel.flatpak" "$app"
    echo "bundle: $here/kestrel.flatpak"
else
    flatpak-builder "$@" --install "$cache/build" "$manifest"
fi
echo "run: flatpak run $app"
