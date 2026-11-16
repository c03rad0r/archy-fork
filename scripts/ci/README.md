# Isolated proposal checks

`check-proposal-isolated.sh SOURCE_REPOSITORY NEW_RESULT_DIRECTORY` is a trusted
worker entry point. Review and install it outside the proposal checkout before
connecting it to an automatic watcher. Never execute the candidate's copy as a
host script. It does not publish comments, change a timer, sign releases or
configure host services.

The caller supplies immutable image IDs through `ARCHY_CI_NODE_IMAGE` and
`ARCHY_CI_RUST_IMAGE`, plus an independently reviewed executable
`ARCHY_CI_TRUSTED_TEST_RUNNER`. The Node image must run Node 22; npm is pinned to
11.11.0, matching the current lockfile. The Rust image must include the compiler
and the suite's disposable runtime dependencies (Tor, FFmpeg, D-Bus, NetworkManager
with Python GI bindings, Podman/Quadlet, and a production CLI verifier fixture).

Each run creates a standalone Git clone with exact commit metadata and separate
Cargo/package caches. Containers receive only this disposable source and these
caches. They receive no host home, credentials, service sockets or host network.
The cache is on disk rather than the small temporary root filesystem. CPU,
memory, process counts and timeouts are bounded. Compilation uses one Cargo job
and disables incremental builds to fit the ARM worker's memory envelope.

The default `all` phase performs frontend script checks, type checks, bounded
Vitest workers and production build, followed by workspace format/lint checks
and each backend package through the trusted networkless execution runner.
`ARCHY_CI_PHASE=frontend` or `backend` supports focused qualification; receipts
explicitly label the phase and never call a partial run a complete pass. All
logs, source and per-package statuses remain in the new result directory on
failure. Existing result directories are refused instead of overwritten.

The main backend's protected-launch checks require the exact enforcing AppArmor
policy and other kernel isolation support. Installing a container image cannot
supply a missing host kernel guard. Such a failure must remain failed and block
protected-launch acceptance; do not replace it with a skip or grant a wider
privilege. Full installed-device acceptance remains separate from this CI.

The focused publishing crate shares the real FIPS policy and facts sources.
Its unavailable host adapters refuse all privileged operations and never select
a legacy privileged-command fallback. Actual host transport integration is
covered by the main backend suite, not simulated successful calls in the
focused crate.
