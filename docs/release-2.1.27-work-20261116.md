# 2.1.27 work and acceptance checkpoint

Worktree: `/home/archipelago/Projects/archy-ota-fips-2.1.27-20261116`, branch `fix/ota-fips-2.1.27-20261116`. Preserve the independent AIUI review branch and the other agent's 2.1.26 ISO work. This file tracks the requested 2.1.27 scope; source changes are not release acceptance.

## Requested scope

- Ensure every node below FIPS `0.5.3+archy.handoff1` reaches that version in the next OTA, with architecture-correct packages and failure recovery. Beta has a protected D09 OS update candidate and a narrower signed-binary host-fixup path active on public-profile nodes. The 2.1.26 application OTA did not include the FIPS handoff; Nostr Office remained on `0.4.1-1`. The .27 source carries pinned amd64 and arm64 package bytes in the signed backend and attempts an idempotent host fixup with a retained intent that prevents automatic retry after an uncertain dpkg outcome. The arm64 package is a new cross-built private candidate: its contents and architecture are checked, but an installed ARM upgrade has not passed. Actual Nostr Office OTA UAT and ARM installed qualification remain mandatory. Protected D09 nodes need their separately admitted OS transaction and must not use the public fixup.
- Carry the reviewed AIUI integration through its own UI/UX UAT and artifact/install acceptance. See `docs/aiui-next-build-review.md`; do not silently treat the open AIUI proposal as merged.
- Web5 Private Keys: one security modal password prompt, no second field, full-width Unlock.
- Marketplace searches on Graphene/OpenWRT/LoRa: only `wss://relay.archipelago.builders`, only signed listings by `npub1h0j47hz4u487zfv5vslennkqjp3fc0kvu76grs5ha3ne8ju6nvcsls7d88`.
- Listings relay app in the catalog with seller-only publishing and public reads. Yaya's separate UAT container and public HTTPS/WSS route are working; managed app installation from a signed catalog is still pending. Existing host relay on port 7777 is untouched. Authorized seller publication still needs operator test content.
- Add the public relay to the default installed relay set and show it in Web5 relay management. Existing nodes receive a one-time migration; operator disable/removal after migration persists.
- Home card entrance animation runs on dashboard login, not on returning to the Home tab.
- Returning logins play only the short typing clip; the long intro file belongs to the first install. Validate this on a real installed browser.
- Public mesh: move a sender name embedded at the start of received public channel text into the sender label, removing the repeated prefix from the body.
- Archipelago channel: label “All nodes over FIPS”, prefer FIPS with Tor fallback and deliver to peers concurrently; report partial delivery instead of claiming full success. Verify live FIPS and fallback routes.
- Mobile mesh composer: keep the Send button inside the row at narrow widths. Verify on a real phone-sized viewport.

## Evidence so far

- Relay migration isolated backend tests: 26 passed. Catalog manifest validation: 18 passed; catalog drift strict check passed. Yaya HTTPS/WSS NIP-11 and unauthorized signed event rejection passed; local disposable permitted-key/persistence fixture passed. This is direct UAT, not a managed app install.
- Private Keys, marketplace and Home focused UI tests passed. Final AIUI and neode typechecks passed with temporary dependency links. Focused audio and channel parsing: 28/28; Mesh view rendering: 9/9; RPC client: 95/95. Backend node-message isolated tests: 8/8; changed Rust compiled. Relay migration isolated tests: 26/26. FIPS pinned package SHA and partial-state isolated tests: 2/2 after both architecture packages were wired into source.
- Read-only Nostr Office check: `fips 0.4.1-1`, x86_64, active managed FIPS service. No package operation was run there.
- Private arm64 FIPS candidate: `fips_0.5.3+archy.handoff1_arm64.deb`, SHA-256 `15cfd6d1d16f0ac63e66f16e20fed83f679931987f2240d1395108a17c248f35`. The cross-builder image is `sha256:09d9ad5a988c39bbab524f0824c1a06350731cb70e60b804b705d79b7727b2b3`; source commit `f4a5b4a8e61e340e6be7551608109a5c399f8353`, pinned official arm64 base SHA-256 `8b1dc54163cd99f92f13845296f6511f5683e9d5635da51400b27f0dd5f07b48`. The two patched binaries are AArch64 ELF; the raw package inventory differs from upstream only in `DEBIAN/control`, `usr/bin/fips` and `usr/bin/fipsctl`. Both binaries started under isolated AArch64 user emulation and reported the expected target. No ARM package install or service/runtime test has run.
- Operator-designated private OTA UAT target: Nostr Office, once the .27 candidate is complete. The acceptance must use the actual signed OTA path and verify the FIPS package version, service, routes, application health and preserved state. A manual `dpkg` install does not count.
- Read-only fleet prerequisite check: `archipelago-d09-lifecycle.service` is `LoadState=not-found` on Nostr Office, Framework and Yaya. The protected OS update code exists in beta source, but these installed nodes do not have its administrator-installed owner prerequisite. Framework and Yaya already have `fips 0.5.3+archy.handoff1`.
- Playwright checked the actual mesh stylesheet and composer row at 320, 375 and 430 px: the Send button's right edge equals the row's right edge in each case. This is a CSS geometry check, not installed-phone UAT.

## Exit required

Finish source and tests, build private signed candidate artifacts on both architectures, then run the operator-requested private Nostr Office OTA UAT. Verify that the OTA installs FIPS 0.5.3 on older installed nodes and preserves the service/data on failures; install the managed relay app on Yaya without conflicting with the host relay; run HTTPS/WSS and seller publication UAT; run UI/UX UAT on mobile and desktop; complete mirror/review gates before any publication. The operator's later instruction to finish all .27 work supersedes the earlier build hold. Public publication still requires explicit authority under AGENTS.md. Do not claim zero failures or release completion from local tests alone.

The FIPS path requires (1) an architecture-matched signed package, (2) per-node package-state preflight and one-time intent, (3) package/service verification on an old installed node through the actual OTA, and (4) separate D09 admission for any protected node. Preserve any uncertain dpkg outcome for administrator reconciliation; never retry maintainer scripts or claim rollback of package effects from application rollback.
