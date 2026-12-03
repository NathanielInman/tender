#!/usr/bin/env bash
# Ubuntu 24.04 does not package gtk4-layer-shell; build it from source.
# Installs both the shared and the static library under /usr/local.
set -euxo pipefail
# v1.3.0. A tag can be moved and this gets installed with sudo, so fetch the commit itself.
commit=1c963c51514581c41b9bdae08cdf69171265cdda
sudo apt-get update
sudo apt-get install -y libgtk-4-dev libwayland-dev wayland-protocols meson ninja-build
git init -q /tmp/gtk4-layer-shell
cd /tmp/gtk4-layer-shell
git fetch -q --depth 1 https://github.com/wmww/gtk4-layer-shell "$commit"
git checkout -q --detach "$commit"
meson setup build --prefix=/usr/local -Ddefault_library=both -Dintrospection=false -Dvapi=false -Dexamples=false -Ddocs=false -Dtests=false
ninja -C build
sudo ninja -C build install
sudo ldconfig
