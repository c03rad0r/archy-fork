# AIUI next build: reviewer guide

Branch: `fix/aiui-next-build-20261115`. This proposal is independent of the
release worktrees. It changes source and UI only; no node installation, OTA,
catalog publication, or app deployment is included.

## What to review

- Chat selection persists a nonsecret provider/model choice, filters the live
  priced Routstr catalog, and defaults to a model only when the catalog
  explicitly advertises a TEE. The label means provider-advertised capability;
  AIUI does not verify remote attestation. The host tells AIUI which Claude,
  OpenAI, and local connections are configured. Routstr funding uses the
  existing Lightning-to-ecash receive flow and spending allowance.
- Sending clears the composer and keeps failed drafts safe from overwriting
  newer edits. Routstr sends image blocks. The native text-only assistant
  refuses an image before creating a chat turn.
- Node results are permission-gated. The backend can list installed apps and
  the node's authenticated App Store catalog separately; catalog components
  are filtered from the latter. Routstr questions can include only requested
  node status, app, wallet, network, Bitcoin, file, and IndeeHub film data.
  Structured native content belongs to the assistant turn and is restored
  when that prompt is selected. Empty node results offer an explicit web
  action, subject to Web Search permission. Web results are labeled and
  scoped to the selected prompt.
- Blocked websites open in a browser from the detail view. The image detail
  reserves half the context height for the image and keeps Back outside it.
  Accessible same-origin video files can supply a thumbnail; remote or
  protected media retain a fallback without triggering a purchase.
- Actual Routstr Cashu sends receive the `AIUI / Routstr` transaction label.
  Unrelated sends retain their own labels; the label is persisted with the
  wallet transaction.
- Modify OS and Build Apps grants are default closed and excluded from bulk
  Enable all. AIUI explains a disabled grant and states the planning-only
  limit when enabled. No shell, builder, OS mutation, install, or publication
  tool is exposed by these grants.

## Maintainer UI/UX acceptance

Requires UI/UX UAT approval from the maintainer before merge.

Screens and flows to review:

1. **Chat, `/dashboard/chat`**: Open without a working AI connection. Follow
   Routstr setup: add ecash through Lightning, set an allowance, then continue.
   Check zero balance, unknown balance, no allowance, loading, error, and
   success. No funding should occur simply by opening setup.
2. **Chat, `/dashboard/chat`**: Open model search, search by name/provider,
   select an advertised TEE model, navigate away and reopen. Check no-results,
   catalog unavailable, configured Claude/OpenAI/Ollama visibility, and
   provider-advertised privacy copy. Check desktop and phone, light and dark,
   and kiosk where used.
3. **Chat and Content, `/dashboard/chat`**: Ask for node status, installed apps,
   App Store apps, files, and IndeeHub films (TopDocs and Archipelago). Click
   older and newer prompts. Verify each prompt shows only its own content on
   desktop and native phone, including when Content was already open. Check
   empty, loading, error, and success with relevant AI Data Access grants both
   off and on. Select Search web instead only on an empty node result and
   confirm the separate web label and prompt scope.
4. **Chat, `/dashboard/chat`**: Send text and images via Routstr, force a
   provider error, then edit a new draft while the request is pending. Check
   clear-on-send, failure recovery, no duplicate send, and an explicit refusal
   for an image with a text-only native provider.
5. **Content, `/dashboard/chat`**: Open a website such as `mempool.space` and
   use the browser link; Back must stay usable. Open a small and a large image;
   each image region should occupy half the context view. Open locally playable
   video and protected/remote media to check thumbnail/fallback and no payment.
6. **Settings, `/dashboard/settings` (AI tab), and Chat**: Toggle Modify OS and
   Build Apps individually, then use Enable all/Disable all. Ask for an OS
   change and an app build with each grant off/on. Expect only a planning
   response and no host mutation. Review wallet transaction history after a
   real Routstr spend and after a restart; unrelated ecash sends must retain
   their labels.

Use a test node with AIUI, an IndeeHub source, a signed App Store catalog,
Routstr allowance/ecash and optionally configured Claude/Ollama. UI checks
require the maintainer; source tests and a healthy service are insufficient.

## Future execution boundary for Modify OS and Build Apps

The current assistant has a curated backend tool registry, default-closed
grants, a confirmation gate and an evaluation harness. It lacks a restricted
build workspace and a safe OS mutation service. A later implementation must
make the grants eligibility to request a proposal only. Build Apps needs a
request-scoped checkout at a reviewed ref, pinned instruction hashes, an
unprivileged builder with no host credentials/data mounts, bounded resources,
network disabled by default, artifact digest, dependency diff and test logs.
Installation and publication need separate operator action. Modify OS needs
typed change proposals against an exact image/source commit, validated paths,
isolated checks, rollback and a separate release/OTA approval. Exact-action
approval must bind actor, session, target, parameters, artifact and expiry;
revocation and replay must be tested. A grant must never become root shell.

Threat checks before adding execution: untrusted repository instructions and
build scripts, wallet exfiltration, path/symlink/mount escape, egress, resource
exhaustion, stale base, interrupted rollback, revocation and confirmation replay.
Podman isolation options and systemd sandbox settings require verification on
the actual target kernel and user namespace configuration. Design inputs:
[OWASP AI Agent Security](https://cheatsheetseries.owasp.org/cheatsheets/AI_Agent_Security_Cheat_Sheet.html),
[Podman run](https://docs.podman.io/en/latest/markdown/podman-run.1.html), and
[systemd.exec](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html).

## Validation boundary

Source checks on this branch: AIUI 422/422 tests across 21 files; related
neode Chat/content/provider/context/permissions tests 80/80 across 7 files;
isolated backend `assistant::tools::tests` 19/19; `cargo check -p archipelago`;
AIUI and neode type checks; production builds of both frontends; and AIUI
lint with zero errors (3,546 warnings). The
backend runner used `scripts/test-backend-isolated.sh`, not unrestricted Cargo
tests. These prove source behavior only. The prior backend run with 18/19
passing exposed a stale registry count assertion; it was corrected and rerun
successfully. The earlier broad AIUI/neode runs exposed tests expecting eager
content loading and old setup events; those were updated to check the requested
behavior, and the final sets passed.

Installed-node function, spend labeling after restart, physical/kiosk layout,
and maintainer UI/UX approval remain explicit review gates.
