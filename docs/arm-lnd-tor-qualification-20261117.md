# ARM64 LND Tor image qualification

The ARM dependency uses upstream Tor 0.4.9.17, packaged as app wrapper 1.0.1.
The wrapper version satisfies LND's existing `>=1.0.0` dependency contract.
`apps/lnd-tor/Dockerfile.arm64` records the native recipe; other package pins
and the Tor configuration are unchanged. The previous Tor 0.4.9.15-r0 pin
was unavailable from the authenticated Alpine ARM repository.

Native build, version/configuration checks, full bootstrap, and SOCKS5
negotiation passed. The signed APK index SHA256 was
`7213c3360aee0824db03715bfa0dad2c365c8942893aecf0c4f3b26a389620ba`;
the signature-verified Tor APK SHA256 was
`c232588cff44cf69493a9549f7ec71e42907b793ebeb5273eb5a399f5a81534a`.

The OCI transport archive SHA256 is
`c25d3c3baaabd1ad42c5acaf4d6aef42ff9888fa85e2f5850e14ffe6e34d7ed6`.
Export changed compressed-layer serialization. Every uncompressed layer and
the image configuration remained identical to the native-tested image.
The transport child is
`sha256:b5a0d809959a5a4bd4ae9a8d0f8ed16b7815f66cba5700e3f200bc67aa6113d9`.
The separately fleet-signed ARM-only index is
`source.archipelago-foundation.org/lfg2025/lnd-tor@sha256:516de7c9c85e839cd845439b67addf3ec0a8d79d7bd0943aeb0cc7a0f349d1a5`.

The production allowlist binds this index only to `aarch64`, retains the
existing x86 image only for `x86_64`, and rejects unsupported targets.
Catalog admission, image signatures, lifecycle intent, readiness, network
checks and installed-device acceptance remain required. These image checks
alone do not establish installed LND acceptance or authorize publication.
