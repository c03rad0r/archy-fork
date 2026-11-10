#!/bin/sh
# Fixed authenticated build inputs only; runtime policy replaces this owned file.
set -eu
root=${1:-/}
mkdir -p "$root/etc/apt/sources.list.d"
# Known distribution defaults in a disposable image, never an installed node.
rm -f "$root/etc/apt/sources.list" "$root/etc/apt/sources.list.d/debian.sources" "$root/etc/apt/sources.list.d/archipelago-security.list"
cat > "$root/etc/apt/sources.list.d/archipelago-build.sources" <<'SOURCES'
# Archipelago image build sources
Types: deb
URIs: http://snapshot.debian.org/archive/debian/20261109T224401Z/
Suites: trixie
Components: main contrib non-free non-free-firmware
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg
Check-Valid-Until: no

Types: deb
URIs: http://snapshot.debian.org/archive/debian-security/20261109T173309Z/
Suites: trixie-security
Components: main contrib non-free non-free-firmware
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg
Check-Valid-Until: no
SOURCES
