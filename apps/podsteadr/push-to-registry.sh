#!/usr/bin/env bash
# Explicit publication helper: build exact reviewed sources, then push images.
# Invoking this script is a registry publication action, not a local build check.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export REGISTRY="${REGISTRY:-source.archipelago-foundation.org}"
export NAMESPACE="${NAMESPACE:-lfg2025}"
export VERSION="${1:-1.0.0}"
export TMPDIR="${TMPDIR:-$HOME/.cache/podman-build-tmp}"
mkdir -p "$TMPDIR"
bash "$SCRIPT_DIR/build-from-prototype.sh" "${PODSTEADR_REPO:-$HOME/podsteadr}" "${PLAYER_REPO:-$HOME/podsteadr-player}"
digest_dir=$(mktemp -d "$TMPDIR/podsteadr-push-digests.XXXXXX")
for image in podsteadr podsteadr-player; do
    podman push --digestfile "$digest_dir/$image.digest" "$REGISTRY/$NAMESPACE/$image:$VERSION"
done
echo 'Images pushed; use recorded digests in a reviewed signed catalog before installation.'
