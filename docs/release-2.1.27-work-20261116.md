# 2.1.27 work and acceptance checkpoint

Worktree: `/home/archipelago/Projects/archy-ota-fips-2.1.27-20261116`, branch `fix/ota-fips-2.1.27-20261116`. Preserve the independent AIUI review branch and the other agent's 2.1.26 ISO work. This file tracks the requested 2.1.27 scope; source changes are not release acceptance.

## Requested scope

- Ensure every node below the qualified FIPS `0.5.3+archy.handoff1` reaches that version in the next OTA, with architecture-correct packages and failure recovery. Beta has a protected D09 system update path; the public application updater is a separate backend/frontend path. D09's current OS contract accepts reviewed Debian repository packages and host-specific whole-suite plans, not this custom Archipelago FIPS package. The 2.1.26 public application OTA therefore did not update FIPS; Nostr Office remained on `0.4.1-1`. The current qualified Archipelago package is amd64 only. Extend the protected package path for the signed custom package, qualify any prerequisite on older installed nodes, and test actual upgrades before release.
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
- Private Keys, marketplace and Home focused UI tests passed. UI typecheck passed after the mesh/audio edits with the AIUI dependency links present. A later check exposed one new test-only `Array.at` target error (fixed in source) and missing AIUI packages after those temporary links were removed; repeat the final check after dependencies are made available and the user finishes adding scope. Focused audio and channel parsing: 28/28; Mesh view rendering: 9/9; RPC client: 95/95. Backend node-message isolated tests: 8/8; changed Rust compiled. Relay migration isolated tests: 26/26.
- Read-only Nostr Office check: `fips 0.4.1-1`, x86_64, active managed FIPS service. No package operation was run there.
- Read-only fleet prerequisite check: `archipelago-d09-lifecycle.service` is `LoadState=not-found` on Nostr Office, Framework and Yaya. The protected OS update code exists in beta source, but these installed nodes do not have its administrator-installed owner prerequisite. Framework and Yaya already have `fips 0.5.3+archy.handoff1`.
- Playwright checked the actual mesh stylesheet and composer row at 320, 375 and 430 px: the Send button's right edge equals the row's right edge in each case. This is a CSS geometry check, not installed-phone UAT.

## Exit required

Finish source and tests; after the user finishes adding 2.1.27 scope, build signed candidate artifacts on both architectures; verify 2.1.27 OTA installs FIPS 0.5.3 on older installed nodes and preserves the service/data on failures; install managed relay app on Yaya without conflicting with the host relay; run HTTPS/WSS and seller publication UAT; run UI/UX UAT on mobile and desktop; complete mirror/review gates before any publication. Release builds and publication are explicitly on hold pending further user changes. Do not claim zero failures or release completion from local tests alone.

The FIPS path requires (1) a qualified, reviewed protected package transaction that can authenticate the custom FIPS package, (2) the documented machine-specific D09 prerequisite installation on each older public-profile node, (3) an architecture-matched signed package and per-node preflight, and (4) actual package/service verification on the node. Application-only OTA cannot silently substitute for these steps. Preserve any uncertain dpkg outcome for administrator reconciliation; never retry maintainer scripts or claim rollback of package effects from application rollback.
