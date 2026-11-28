#!/usr/bin/env bash
# Build inside a disposable Debian trixie builder with deb-src configured.
set -euo pipefail

patch_file=$(realpath "$(dirname "$0")/preloaded-rootless.debdiff")
if [[ $(id -u) == 0 ]]; then
    echo 'Run the package build as an ordinary user.' >&2
    exit 1
fi
work=$(mktemp -d "$PWD/podman-build-XXXXXXXX")
cd "$work"
apt-get source podman=5.4.2+ds1-2
cd podman-5.4.2+ds1
patch --batch --fuzz=0 -p1 < "$patch_file"
dpkg-checkbuilddeps
export GOPROXY=off GOTOOLCHAIN=local
dpkg-buildpackage -b -us -uc
