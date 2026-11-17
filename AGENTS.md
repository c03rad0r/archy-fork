## Unit tests on a live node

Run backend unit tests through `scripts/test-backend-isolated.sh`. Do not run
unrestricted `cargo test` on a node with installed apps: older mocked-runtime
tests still reached real service commands. The runner isolates wallet data,
service buses, container storage, networking, and process IDs. Compilation with
`cargo test --no-run` is safe. Keep separately authorized live checks explicit.

## Active release regression checklist

Before resuming release work, read
`docs/post-1.8.22-regressions-20261001.md` and retain its unfinished tasks.
The operator requested that every reported issue be tracked, fixed and tested
before another OTA/ISO. Keep source/unit-test results separate from actual-node
acceptance. In particular, paid-file recovery must not send another payment,
and app cleanup must preserve wallets, persistent data and uninstall decisions.
Do not mark the new paid-file incident resolved merely because the earlier
Framework LND startup incident was closed.

## ISO size and compression acceptance

For every ISO build, compare total bytes and payload sizes with the previous
published ISO of the same architecture and bundled/unbundled variant. Record
and explain growth before publication; do not silently ship avoidable overhead.
Use lossless compression for rootfs and source archives where the actual
installer supports it, and retain filesystem/boot-image compression. Verify
decompressed content hashes against the original inputs and test the final
compressed artifact through boot, installation, reboot and login. Preserve
archive permissions, ownership, links and required offline payloads; never
remove installation or recovery functionality merely to reduce size. Record
compression settings and final size/hash with the build receipt. A smaller ISO
or a successful archive listing alone is not installation acceptance.

## UI/UX changes need maintainer UAT

Applies to every contributor and every AI agent. A change "touches UI" when it
alters anything a person sees or does in the dashboard, an app UI, the kiosk or
the setup flow: files under `neode-ui/` or `web/`, locale strings, styles and
assets, launch surfaces in app manifests, or backend changes that alter
UI-visible text, settings, states or errors.

When a PR touches UI:

- Start the PR description with this line, verbatim:
  `Requires UI/UX UAT approval from the maintainer`
- Follow it with a `Screens and flows to review` section listing:
  - each affected screen, by name and route;
  - each flow to walk through, as numbered steps from where it starts;
  - the states to check: empty, loading, error, success, and anything else
    the change adds;
  - layouts to check: desktop and phone width, light and dark, and kiosk if
    affected;
  - any setup the reviewer needs first (an app installed, a setting on, test
    funds);
  - what changed, so the reviewer knows what to compare.
- Do not merge, and do not mark the PR approved, until the maintainer has
  approved the UI/UX. An agent never approves its own UI change.

## Gitea and ngit mirror parity

Nostr Git (`ngit`) is the canonical contribution and review platform. Gitea
(`origin`) mirrors accepted code on `main` and release tags. Both are required
publication mirrors; duplicate PRs and proposal branches on Gitea are not required.
For every change, including fixes and release preparation:

- Review and merge once. Push the exact same resulting commits to both mirrors;
  never independently squash, rebase or merge the same change on each platform.
- Open new contributions and PRs on ngit; review and merge there, then mirror the
  exact accepted main commits to Gitea. Record the ngit proposal and resulting
  merge commit in the release ledger. Existing Gitea PRs must be reviewed and
  explicitly linked to their ngit replacement or accepted result before closing;
  do not abandon contributions or mark unmerged changes as merged. PR numbers,
  reviews and discussions remain platform-specific; matching Git refs does not
  prove their synchronization.
- Push main and release tags to both mirrors. Preserve commit history
  and annotated tag objects/signatures. Do not resolve drift by force pushing,
  deleting remote refs, or rewriting published history without explicit approval.
- After publishing source, run `python3 scripts/check-git-mirrors.py --local`.
  Include each additional shared branch or release tag with repeated `--ref`
  arguments (full `refs/heads/...` or `refs/tags/...` names).
- Before OTA, catalog or ISO publication, require matching reviewed local and
  remote main and release tag refs, and record ngit PR dispositions in the
  release acceptance ledger. A failed push, unavailable mirror, missing ref or
  mismatch blocks publication; never describe a partial push as synchronized.
  Run `--all` for a complete advertised branch/tag audit; a main-only pass must
  never be described as full historical mirror parity. Proposal-only branches
  may intentionally differ. Existing unrelated drift
  must be inventoried explicitly rather than silently overwritten.


## Keep release listings current

- For every published update, update the current release on both canonical ngit
  and Gitea. This includes OTA/feed changes, catalog changes, Companion updates,
  ISO publication, acceptance results and corrections to known limitations.
- Keep both release descriptions consistent: identify the exact version, tag
  and source commit; link the current Companion APK and published artifacts;
  include ISO checksum/download when accepted; state pending work accurately.
- Update the existing version's listing when adding artifacts or correcting its
  status. Do not rebuild, retag or replace signed artifacts merely to edit notes.
- Verify the public Gitea release and the actual Git Workshop release page after
  each update, including links and artifact metadata. Relay acknowledgements or
  local caches alone do not establish what users can see.
- Ngit release listings start at 2.1.26. Keep later releases current and preserve
  historical OTA/recovery assets even when retiring older release listings.

- Use a clearly labelled `Downloads:` section with descriptive Markdown links,
  followed by a concise `Validation:` paragraph. Preserve this readable format
  on both Gitea/source.archipelago and ngit/Git Workshop for every release.
- List the versioned Android Companion, accepted ISO installer, signed OTA
  manifest, backend and frontend there. Add the ISO link and its checksum when
  the ISO is published; do not leave it only in prose elsewhere in the notes.
- Add ARM downloads to the same section when qualified and published. Label
  architecture and artifact type explicitly (for example ARM64 backend versus
  a full installer/image), and keep x86 and ARM links clearly distinguishable.

## Signed App Store acceptance for every release

- Regenerate and compare the app catalog for each release. Changed catalog
  contents require a fresh release-root signature; unchanged bytes may retain
  their existing verified signature. Never publish unsigned catalog changes.
- Verify the exact catalog signature and contents used by the candidate, and
  repeat verification against the public feed before publication.
- A signature check alone is insufficient: on a fresh installed ISO, verify
  authenticated catalog delivery and visible App Store entries after boot and
  login. Test recovery from a temporary catalog fetch failure; never cache that
  failure as a successful empty store. Record actual wallet Bitcoin/LND install
  acceptance separately from catalog visibility.
