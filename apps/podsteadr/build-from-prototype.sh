#!/usr/bin/env bash
# Build reviewed, exact source exports locally. This does not admit catalog images.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ARCHY_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
REPO_DIR="${1:-$HOME/podsteadr}"
PLAYER_DIR="${2:-$HOME/podsteadr-player}"
REGISTRY="${REGISTRY:-source.archipelago-foundation.org}"
NAMESPACE="${NAMESPACE:-lfg2025}"
VERSION="${VERSION:-1.0.0}"
command -v podman >/dev/null
export TMPDIR="${TMPDIR:-$HOME/.cache/podman-build-tmp}"
mkdir -p "$TMPDIR"
work=$(mktemp -d "$TMPDIR/podsteadr-reviewed.XXXXXX")
echo "Preserving build contexts and receipts in $work"
bash "$ARCHY_DIR/docker/podsteadr/prepare-source.sh" "$REPO_DIR" "$work/app"
bash "$ARCHY_DIR/docker/podsteadr-player/prepare-source.sh" "$PLAYER_DIR" "$work/player"
cp "$ARCHY_DIR/docker/podsteadr/Dockerfile" "$work/app/Dockerfile.archipelago"
cp "$ARCHY_DIR/neode-ui/public/nostr-provider.js" "$work/app/.archipelago-nostr-provider.js"
sha256sum "$work/app/.archipelago-nostr-provider.js" | cut -d' ' -f1 > "$work/app/.archipelago-provider-sha256"
printf '.git\n**/node_modules\n**/data\n.env\n**/.env\n' > "$work/app/.containerignore"
for component in app player; do
    image=podsteadr
    [[ "$component" != player ]] || image=podsteadr-player
    podman build --format=docker --pull=never --http-proxy=false \
        --network=slirp4netns:allow_host_loopback=false --jobs=1 \
        --cpu-period=100000 --cpu-quota=200000 --memory=2g --memory-swap=2g \
        --iidfile "$work/$component.image.id" \
        --file "$work/$component/Dockerfile.archipelago" "$work/$component"
    podman tag "$(cat "$work/$component.image.id")" "$REGISTRY/$NAMESPACE/$image:$VERSION"
done
echo 'Local images built; digest publication, signed catalog and installed acceptance remain required.'
