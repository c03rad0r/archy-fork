# 2.1.27 App Store image trust handoff (2026-11-18)

## Reproduced failure

On allshookup (`100.100.84.95`), `package.install indeedhub` fails because the
image has no signature claim. The 2.1.26 runtime rejects both absent claims and
the `cosign://...` placeholder. The node has neither `cosign` nor the fleet
public key. Its cached App Store catalog is release-root-signed and refreshes;
the failure is the catalog's image references, not catalog delivery. The
installed 2.1.26 binary hash matched the signed release manifest during this
investigation, so the reported binary mismatch was not reproduced.

## Candidate code in this branch

The runtime may pull an immutable `registry/repository@sha256:<digest>` only
when that digest appears in an anchored, verified app catalog. It pulls by
digest over TLS. A real cosign claim still uses cosign verification and fails
closed if its key or verifier is missing. This is an alternative image proof,
not an unsigned-image bypass. The direct and legacy pull paths still reject
unproven image references.

`scripts/check-public-app-store-trust.py` checks every visible App Store app,
its declared dependencies, catalog primary and stack overrides, and selectable
versions for immutable image references. `scripts/release_payload.py` invokes
it after independent release-document and catalog signature verification, so
OTA/ISO publication qualification rejects an incompatible feed.

## Current release blockers

- The current signed catalog has **zero** usable real image signature claims:
  62 absent and six placeholders. It contains mutable tags. The new gate
  currently reports 106 failures. Neither this patch nor the old catalog alone
  repairs installed 2.1.26 nodes; a binary OTA and a new signed digest-pinned
  catalog must be delivered together.
- A partial **unsigned, do-not-sign** digest conversion and registry audit are
  at `/home/archipelago/Reports/beta-release-completion-20261109/beta2127-app-store-incident-20261118/`.
  The partial file leaves 11 gate failures: unsigned plus Podsteadr's four
  image-backed components and Qortal missing from the signed catalog. These
  five components need real, reviewed registry images and catalog entries.
- Qortal's provenance receipt explicitly says independent review is pending
  and does not grant publication or installation authority. Podsteadr source
  repos were unavailable locally when audited. Do not fabricate tags or sign
  these images without source/provenance review.
- The Gitea/registry host had a confirmed privileged-webshell incident. Before
  signing any digest from that registry, establish provenance against trusted
  source/build evidence. The signed catalog makes a registry digest executable
  on every node, so registry availability alone is insufficient.
- Legacy hardcoded stack installers can still attempt mutable tags if their
  orchestrator manifests are absent. Fresh ISO and OTA acceptance must prove
  the manifest-driven path is installed and used; legacy fallback is fail
  closed by the image gate.

## Acceptance for the ISO/OTA agent

1. Review and integrate this branch commit, resolve any source divergence, and
   keep the publication hold.
2. Complete trusted images for all visible image-backed apps, pin every
   manifest, stack override and selectable version in a release-root-signed
   catalog, and run `python3 scripts/check-public-app-store-trust.py` until it
   reports zero errors. Keep the cryptographic catalog verification in the
   production gate.
3. On fresh x86 and ARM ISO installs, install at least one single-container app
   and a multi-container app from the displayed App Store. Verify the app
   reaches running/healthy and survives refresh/restart. Test every distinct
   pull path represented in the catalog.
4. On a private 2.1.26 node, apply the candidate OTA and signed catalog,
   install IndeeHub from the App Store, verify all its components become
   healthy, then verify an update and reboot. Check a deliberately tampered
   catalog, wrong digest, and missing cosign prerequisite still fail closed.
5. Keep source tests, artifact verification, installed-node checks and
   operator acceptance distinct. Publish only after the required review and
   mirror parity gates in `AGENTS.md` pass with explicit release authority.
