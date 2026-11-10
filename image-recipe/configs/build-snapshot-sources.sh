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
mkdir -p "$root/usr/local/lib/archipelago" "$root/etc/apt/apt.conf.d"
cat > "$root/usr/local/lib/archipelago/check-build-indexes.sh" <<'CHECK'
#!/bin/sh
set -eu
check() {
    expected=$1; shift
    [ "$#" -eq 1 ] && [ -f "$1" ] || exit 1
    actual=$(sha256sum "$1"); actual=${actual%% *}
    [ "$actual" = "$expected" ] || { echo 'Build snapshot InRelease hash mismatch' >&2; exit 1; }
}
check 0584fba32e13e0ab8285fb16c27adea1ec03a73669c18702821094fd6ca86675 /var/lib/apt/lists/*_dists_trixie_InRelease
check a0bfcaff116a6a2b19d6cb81ba69789b8dcaad9cf6b659dd745911b10ca7dcbb /var/lib/apt/lists/*_dists_trixie-security_InRelease
CHECK
chmod 0755 "$root/usr/local/lib/archipelago/check-build-indexes.sh"
cat > "$root/etc/apt/apt.conf.d/98archipelago-build-indexes" <<'HOOK'
// Archipelago image build index lock
APT::Update::Post-Invoke-Success { "/bin/sh /usr/local/lib/archipelago/check-build-indexes.sh"; };
HOOK
