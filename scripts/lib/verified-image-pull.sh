#!/usr/bin/env bash
# Shared first-boot registry admission. No network access for mutable tags;
# every remote digest must verify with the provisioned fleet cosign public key.
verified_image_pull() {
    local image="$1" key="${ARCHIPELAGO_COSIGN_PUBKEY:-/opt/archipelago/scripts/cosign.pub}"
    local verifier=/opt/archipelago/scripts/cosign-native.sh
    if [[ ! "$image" =~ ^[a-zA-Z0-9.-]+(:[0-9]+)?/[^[:space:]@]+@sha256:[0-9a-f]{64}$ ]]; then
        echo 'Refusing registry pull: an immutable SHA-256 image reference is required' >&2
        return 1
    fi
    if [[ ! -f "$key" ]] || ! [[ -x "$verifier" ]] || ! command -v timeout >/dev/null; then
        echo 'Refusing registry pull: provision the pinned cosign key and verifier first' >&2
        return 1
    fi
    python3 /opt/archipelago/scripts/image_verifier_inputs.py --installed || return 1
    timeout --kill-after=5s 60s "$verifier" verify --key "$key" --insecure-ignore-tlog=true "$image" >/dev/null || return 1
    # DOCKER is the existing rootless Podman command prefix from first boot.
    $DOCKER pull --tls-verify=true "$image"
}
