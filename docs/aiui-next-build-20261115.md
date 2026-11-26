# AIUI next-build working checkpoint

## Resume 2026-11-15

The account handoff has ended and work resumed in this isolated checkout.
The concise review/UAT guide is `docs/aiui-next-build-review.md`. The
chronological notes below remain as the audit trail for earlier failures and
decisions. Current verification and ngit PR disposition will be recorded in
the review guide and PR; no merge or release action is authorized here.

## Review handoff 2026-11-15

Source review commit: `ab04fbd12` (after checkpoint commit `aa32db481`).
ngit PR: https://gitworkshop.dev/nevent1qqsq9nczjuw296yytxy4kfdzxpywe9y67d2gl62aw9s7wuqkpnwcregpz3mhxue69uhhyetvv9ujumn8d96zuer9wcjnxtu5
The proposal is open and requires maintainer UI/UX UAT; the review checklist
and source evidence are in `docs/aiui-next-build-review.md`. Ngit's proposal
event reached 9 of 11 relays and is visible through `ngit pr list`. Local,
ngit and Gitea `main` match at `8a6e5ba388c703fd27003b0108897bc93f41fc3b`;
`python3 scripts/check-git-mirrors.py --local` passed for `main`. A local
`main` ref at that exact commit was created in this independent checkout so
the check could compare local refs. No merge, deployment or release publication
occurred. Installed-node/operator acceptance remains open.

## Handoff 2026-11-15 (user requested account switch)

This is an intentional pause, **not completion**. The independent checkout and
branch below contain all uncommitted work; no PR, deployment or release change
has been made. Do not reset or clean this checkout. Resume the full task after
the account switch, using this file and `git status --short` for state.

Most recent edits: Routstr chat payload now includes attached base64 image_url
blocks (the prior native transport still sent only text); embedded non-Routstr
image sends reject before adding a chat turn and restore the draft with a visible
message because `assistant.chat` accepts text only. Native `/freefilms` now
records the selected assistant turn. Backend `app_catalog` tool reads manifest
name/description/version from `/app/*` (the earlier top-level lookup was wrong).
`git diff --check` was clean after these edits. AIUI `npm run typecheck` passed;
AIUI focused Vitest (`unsentDraft`, `autoTitleOutcome`, `providerBridge`) passed
45/45 with `--maxWorkers=1`. These checks do not prove live-node acceptance.

Neode focused Vitest passed 54/54 (`contextBroker`, `aiPermissions`,
`AIConnectionFunding`, `--maxWorkers=1`). Still running at handoff: backend
isolated unit compile/test via `scripts/test-backend-isolated.sh
assistant::tools::tests` in exec session `10515`, log
`/tmp/aiui-next-backend-isolated-r2.log` (was compiling dependencies).
Poll its outcome before rerunning. The backend test is the permitted isolated
runner, never unrestricted cargo test.

Next: finish the neode/backend outcomes, rerun backend `cargo check -p
archipelago` after the latest catalog tool edit, and neode typecheck. Review
the `app_catalog` tool against the exact App Store listing filter (currently
uses all embedded manifest IDs, while the UI filters internal/service IDs).
Add focused tests for the image preflight and app-catalog tool, then review
all per-turn content paths and run final app builds/UI smoke. Rewrite this
chronological checkpoint into concise reviewer documentation, commit on this
branch, and create the **ngit** PR with required first line `Requires UI/UX UAT
approval from the maintainer` and detailed UAT checklist. No mirror merge,
release mutation or live-node acceptance claim.

User explicitly requires isolation from release work and an ngit PR. Work only in
`/home/archipelago/Projects/archy-aiui-next-20261115`, an independent Git checkout
with its own refs/index, branch `fix/aiui-next-build-20261115`, base main
`8a6e5ba388c703fd27003b0108897bc93f41fc3b` (matched ngit and Gitea). Do not copy
patches to the release agent's checkout, update its branch/checkpoint, deploy or
merge this UI work. PR needs maintainer UI/UX UAT approval per root AGENTS.md.

## Requested acceptance

- Persist model/provider selection across navigation and reopening.
- Label actual Routstr Cashu spends in wallet transaction history as “AIUI / Routstr” (including after refresh/restart); avoid relabeling unrelated ecash sends.
- Show only configured Claude/Ollama; use an available Routstr TEE model by
  default. No silent downgrade or unverified claim of attestation/privacy.
- Search/filter available models by name/provider, clear no-results state.
- First open with no working AI setup: concise Routstr-first modal steps,
  existing Lightning-to-ecash receive flow, allowance, then continue. Claude
  configuration belongs in Settings with explicit privacy information, not first run.
- Ground ALL node-based questions in that node's actual resources: status,
  installed apps, App Store catalog, configured services and content sources.
  Discover real App Store apps and IndeeHub films (TopDocs and Archipelago).
  No generic/demo/external results substituted for missing node results.
- Offer an explicit “Search web instead” button on appropriate empty/unavailable
  node results. External search must be a deliberate user action and results must
  be identified as web results, scoped to that prompt.
- Fix website content opening to a failed page: reported reproduction is
  https://mempool.space/ showing “Web page not available” and
  net::ERR_BLOCKED_BY_RESPONSE. Diagnose the actual embed/WebView navigation path;
  respect site framing restrictions and use a supported browser/open-link fallback
  when embedding is blocked. Do not weaken browser security or promise all sites
  can embed. Keep back navigation accessible.
- Results belong only to the selected prompt. Clicking a prompt opens its content
  view, including native mobile, even if the panel was already open.
- Image viewer occupies 50% of its context view independent of intrinsic size;
  back button remains visible and usable.
- Clear submitted composer text on send; restore failed draft safely without
  overwriting newer input. Fix image attachment transport.
- Generate useful thumbnails from available video files; retain a graceful
  fallback for protected/remote media that cannot be sampled without payment.

## Initial completed change / evidence

Wallet bridge previously spread the entire lnd.getinfo reply, including public
identity and connection URIs despite Settings saying no addresses. Changed to an
explicit 8-field summary allowlist. Settings now explains enabled node data may
be included in selected-provider requests, uses read-only wording and lists fields.
Added allowed-only and denied-no-fetch tests. 49 focused neode tests pass in
`/tmp/aiui-next-focused-r3.log`; initial failed test runs retained in r1/r2 logs.
Typecheck initially failed solely because AIUI workspace dependencies were absent;
`corepack pnpm install --frozen-lockfile` is installing them in THIS checkout.
No PR created yet; scope expanded by user before publication.

## Findings to address

- `useAI.ts` activeProvider/activeModel are module refs; syncSelection sends an
  empty Routstr model each activation and resets choice. Native model list always
  includes unconfigured providers and every advertised Routstr model.
- `ChatInput.send` intentionally never clears; sendMessage has no outcome.
- `streamRoutstr` discards message images. Native `streamViaArchy` also sends text
  only. Routstr direct path bypasses node tools, likely explaining discovery gaps.
- `ChatWindow.handlePromptSelect` only reparses assistant text. Structured surfaces
  are not stored on messages, and latest-message watcher overwrites selected content.
- `ChatPage` auto-content watchers explicitly exclude native embedded mobile.
- `ImageDetail` uses intrinsic height/max60vh with overlaid back button.
- Routstr upstream public catalog probe returned403. Use actual advertised metadata
  and do not label arbitrary/non-TEE fallback private. Official API lists models
  and pricing: https://docs.routstr.com/api/endpoints/ . Confidential documentation
  discovery suggests confidential_upstream, but verified attestation is not implemented.

## Resume procedure and remaining implementation

This file is the durable handoff. Read it first after a disconnect, then inspect
Git status and relevant source. It records pending work, not completed delivery.
All changes below remain pending unless explicitly marked complete above.

1. Verify cwd is this isolated checkout and branch is
   `fix/aiui-next-build-20261115`; never switch or edit the release checkout.
   Preserve the five existing wallet-related source edits. Read root AGENTS.md
   and `aiui/CLAUDE.md` before implementation.
2. Check dependency installation from `/tmp/aiui-next-pnpm-install.log` and local
   node_modules. Run actual app typecheck with `-p tsconfig.app.json`, not the
   root references-only tsconfig. Use this checkout's dependencies/build outputs.
3. Implement composer outcome tracking and attachment transport; clear on send,
   restore failed drafts without replacing newer edits. Add focused success,
   failure and image payload tests.
4. Normalize actual model availability/capabilities, persist provider/model
   selection, add searchable picker, and expose configured provider availability
   through the native bridge. Keep secrets out of localStorage. Host activation
   must not overwrite a valid saved model with an empty model.
5. Implement concise Routstr-first setup steps using existing wallet ecash receive
   and allowance controls. No automatic funding/spending. Default only to a
   genuinely advertised available TEE model; fail clearly when none is available.
   Distinguish provider-advertised confidentiality from verified attestation.
6. Store structured results with their assistant turn. Reset all content buckets
   on selection, guard asynchronous responses against stale turn selection, and
   make prompt clicks open Content even on native mobile. Remove eager unrelated
   content painting and demo fallback for native node requests.
7. Ground discovery using real node catalog/content APIs and existing permissions.
   Add the explicit web-search alternative. Diagnose blocked website navigation
   and provide a working browser fallback; do not render a known broken iframe.
8. Make image region 50% of context viewport with stable back controls; generate
   video thumbnails lazily from accessible media, with graceful protected-media
   fallback and no payments triggered by thumbnail creation.
9. Run focused tests then coherent regression, production builds and browser
   checks. Record actual results separately from live-node/operator acceptance.
   Backend tests, if needed, MUST use scripts/test-backend-isolated.sh. Do not
   deploy to Shorty or consume release build resources for this UI work.
10. Review changes, commit in this checkout and create an ngit PR (user authorized).
    First PR-description line MUST be:
    Requires UI/UX UAT approval from the maintainer
    Include Screens and flows to review with routes, numbered flows, states,
    desktop/phone and light/dark coverage, setup requirements and limitations.
    Run the applicable mirror check after source publication. Record PR URL and
    commit here. No merge, release branch edits, or deployment; maintainer UAT
    remains required before merge.

## Key implementation locations

- `aiui/packages/app/src/composables/useAI.ts`: model refs/catalog, provider
  selection, prompt grounding, Routstr payload, native chat and send outcome.
- `aiui/packages/app/src/components/chat/ChatHeader.vue`: model picker/search.
- `aiui/packages/app/src/components/chat/ChatInput.vue`: composer/attachments.
- `aiui/packages/app/src/components/chat/ChatWindow.vue`: submit, prompt selection
  and latest-message watcher; inspect actual path before editing if moved.
- `aiui/packages/app/src/composables/useContentPanel.ts` and `useArchy.ts`:
  content buckets, eager requests, source selection and node context.
- `aiui/packages/core/src/types/message.ts`, `types/nativeBridge.ts`, app
  `stores/chat.ts` and `services/archyBridge.ts`: per-turn content and bridge types.
- `neode-ui/src/components/AIConnectionModal.vue`: status/configured providers,
  Routstr setup and funding; existing ReceiveBitcoinModal ecash flow already
  handles Lightning-to-ecash, do not replace with plain LND receive.
- `neode-ui/src/views/Chat.vue`: native setup/selection messages and activation.
- `neode-ui/src/services/contextBroker.ts`: permission-gated node context/content;
  `neode-ui/src/api/rpc-client.ts`: actual marketplace/catalog methods.
- Find ImageDetail.vue, FilmCard.vue, ChatPage.vue and website content components
  via rg before editing. Reuse existing node thumbnails where available.
- Relevant tests include unsentDraft, autoTitleOutcome, providerBridge, useAI,
  nativeTransientState, contextBroker and aiPermissions. Preserve failure coverage.

## Delivery status

Plan saved locally; initial wallet allowlist/copy fix and focused tests completed.
Broader AIUI fixes, browser regression, commit and ngit PR are still outstanding.
No AIUI changes have been copied into the release agent's checkout or deployed.

New clarification: context scoping applies to **all** content types, not just films/images.

Current in-progress edits also remove eager content painting, add selected-turn clearing/navigation, model search, a stable half-height image viewer, and a browser link in place of blocked website iframe. These require typecheck/tests and further per-turn persistence before delivery.

## 2026-11-15 continuation status

Uncommitted in isolated checkout: added model picker search, stopped eager all-node
content paint on permission activation, clear all content buckets on prompt
selection and explicitly open mobile Content, changed website detail to an
external browser link because sites such as mempool.space refuse framing, made
image detail fixed at half the context height with separate back control, and
added an AIUI / Routstr label at the actual Cashu send commit for Routstr proxy,
backend and account funding paths. Wallet allowlist changes from prior checkpoint
remain. AIUI app `vue-tsc --noEmit` passed. Backend compile-only `cargo test
--no-run -q -p archipelago` started in the isolated checkout; inspect its session
or rerun only if necessary. These edits require focused tests and review. The
selected-turn fix still needs durable per-message structured surfaces and async
stale-response guards to meet the all-content requirement fully. Model
persistence/setup, image transport, app/film discovery, web alternative, video
thumbnails and PR remain pending. Do not describe this as released or accepted.

Verification update: AIUI app typecheck passed. A broad Vitest run reported one
`unsentDraft.test.ts` failure amid localhost:3000 ECONNREFUSED noise; it was
stopped to preserve the reproducer and avoid competing with other work. Run
that focused test with its expected mock/service setup and resolve before PR.
Backend compile-only check was started but stopped while still building; it is
not a passing check. `cargo fmt --check` of the entire workspace was also stopped
because it traversed unrelated packages; use focused formatting on edited Rust
files. No commit or PR has been created.

## End-of-scope research and implementation: Modify OS / Build Apps

User added this after the existing AIUI fixes: research thoroughly how AIUI could
safely modify its own node OS and build apps using Archy's skills/harness style;
then add **Modify OS** and **Build Apps** to AI permissions and an AIUI response
when a request needs one of them but it is off. This is part of the same isolated
AIUI work and must be completed before the PR. User did not authorize turning a
grant into root shell access or an automatic release/deployment path.

Initial repository findings: `core/archipelago/src/assistant/mod.rs` defines ten
backend `PermissionCategory` variants; `grants.rs` persists a default-closed set
under `assistant/grants.json`; `neode-ui/src/stores/aiPermissions.ts` displays and
persists matching categories; `neode-ui/src/types/aiui-protocol.ts` has the bridge
category union. The assistant has a curated tool registry, backend permission
checks, `ConfirmGate`, and an offline evaluation harness; there is no general
OS or app-build capability yet. `apps/build.sh`, `scripts/check-app-build-contexts.py`,
`tests/apps/build-terminal-handler-runtime.sh`, and root `AGENTS.md` contain the
project's existing build/release conventions. Inspect the exact tool dispatch,
caller scope, confirmation binding, build scripts, rootless container support,
Git proposal workflow, and rollback/OTA constraints before choosing operations.

Design direction to validate through research and tests:

1. Treat the two grants as *eligibility to propose a scoped work session*,
   never authorization for a model to run arbitrary commands. Keep them off by
   default and excluded from bulk “Enable all” unless a separate explicit
   operator action enables them. Keep backend and UI grant enums in sync.
2. AIUI's disabled-permission response should say which capability is off,
   link to AI permissions settings, and explain that enabling it permits a
   reviewable proposal only. Gate both at the backend tool layer and at the
   visible UI; backend refusal is authoritative for stale/tampered clients.
3. Build Apps: create an isolated unprivileged workspace tied to one request;
   load only pinned, reviewed Archy skills/instructions; use a restricted tool
   registry (repo read/edit, bounded build/test, artifact inspection); show
   diff, dependencies, test results and manifest; require explicit action
   approval before publishing/installing. No host wallets, credentials, live
   app data or release worktrees mounted into the builder.
4. Modify OS: expose typed operations (e.g. propose a service/config/package
   change), not a shell. Prepare a diff/plan against an immutable current
   image or node snapshot, validate schema and allowed paths, run isolated
   checks, provide rollback, and require exact proposal approval through the
   existing confirmation gate. OTA/release publication remains a separate
   reviewed process. Do not mutate a live node merely because the grant is on.
5. Bind approvals to actor, exact operation/parameters, target node and expiry;
   log proposal, decision, resulting commit/artifact and outcome. Test denial,
   revocation mid-run, replay, prompt injection from repo files/web results,
   path escape, symlink/mount escape, resource limits and interrupted rollback.

External primary-source research started (verify relevant implementation details
before finalizing): OWASP AI Agent Security Cheat Sheet on exact-call approval:
https://cheatsheetseries.owasp.org/cheatsheets/AI_Agent_Security_Cheat_Sheet.html ;
OWASP Prompt Injection Prevention on untrusted tool/retrieval output and execution
boundaries: https://cheatsheetseries.owasp.org/cheatsheets/LLM_Prompt_Injection_Prevention_Cheat_Sheet.html ;
GitHub's untrusted PR workflow warning:
https://docs.github.com/en/actions/reference/security/securely-using-pull_request_target ;
systemd container boundary warning against binding host root:
https://systemd.io/CONTAINER_INTERFACE/ .
These support the isolation/approval design but do not establish that Archy has
implemented it. Complete repo-specific research and implementation before
claiming these features work. Do not confuse the coincidentally named public
“archipelago” research projects in web search with this repository.

## Continuation after "work until completion"

Added default-closed Modify OS and Build Apps categories to backend enum, host
AI permission UI/protocol, and AIUI bridge. Bulk Enable all excludes both;
individual toggles can enable planning only. AIUI responds to detected OS/app
build requests with a settings message when off and a truthful planning-only
message when on. No OS/app execution tools were added. Added nonsecret model
selection persistence and preserved selected Routstr model through empty host
configuration sync. Focused neode permission/context tests passed (49). AIUI
app typecheck failed on an initial misplaced request check and bridge unions;
those were fixed and typecheck passed, but it must be rerun after the model
persistence edit. Existing work remains uncommitted and no PR exists.

Important next checks: add tests for permission-off response and model selection
persistence; compare all backend/UI category lists and update tests that still
assert ten categories. Review bulk-toggle semantics and node grant migration.
Then continue all original AIUI acceptance items above. Do not merge or release.

Further isolated edits: per-turn node content is now stored on the assistant
message and restored on prompt selection; new prompts clear prior content. The
Routstr payload now includes image data, and composer text/images clear on send
and restore after failure if no newer draft was typed. Model picker filters
advertised priced models, marks provider-advertised TEE entries, defaults only
to one explicitly flagged as TEE, and hides unconfigured Claude/Ollama from the
native picker. None of this proves remote TEE attestation. AIUI typecheck passed
before latest model-list changes; targeted chat tests rerunning. Existing old
unsentDraft assertions expect successful text to remain and need updating to
the newly requested behavior, preserving failure/double-submit coverage.

## Active continuation after user flagged stopping

Still uncommitted in isolated checkout. Targeted AIUI draft/auto-title/provider
checks reached 44/45, then the remaining draft attachment test was fixed with a
sync deep draft revision watcher; subsequent focused draft suite passed 24/24.
Added explicit Search-permission enforcement to the node's SearXNG action and
an opt-in “Search web instead” control on empty node content results. Added a
permission-gated host catalog query using the authenticated app-catalog source
and a backend `app_catalog` read tool. The direct Routstr path injects only
node-returned app/film matches as request data. Extended the content bridge
with `films` scope mapped to `content.indeehub-projects`, and `/freefilms`
uses that node source when embedded. Added local same-origin video thumbnail
sampling with timeout; protected/remote content retains fallback. First-run
Routstr setup copy now uses the existing Lightning-to-ecash modal in three
steps and hides unconfigured alternative providers.

Neode app typecheck passed before the latest film/catalog edits; AIUI typecheck
failed on a film field typo (`description` vs `synopsis`), corrected; both
rechecking. Cargo check of backend is still running with output log
`/tmp/aiui-next-cargo-check.log`. Do not mistake any of these for full regression,
installed-node acceptance or PR delivery. Remaining: resolve all current
checks, add focused tests for catalog/films/web and thumbnail, inspect live
node data, review model TEE metadata and native provider status, improve
per-turn all-content scoping, finish OS/build-app harness research/design and
permissions tests, run coherent regression/build/UI checks, commit and create
reviewable ngit PR. Do not deploy/merge.

Research refinement for future execution harness (as of this checkout): the
current assistant's `PermissionCategory`/`Grants` is an eligibility gate,
`tools.rs` is the curated RPC tool registry, `confirm.rs` binds a pending
operation to a node-issued nonce, and `evals.rs` exercises tool/confirmation
outcomes. These pieces can be reused, but the existing chat loop does not
provide a general build sandbox or safe OS mutation service. This PR exposes
both requested permission names as **planning only** and handles disabled
requests in AIUI. A later implementation must add typed proposal tools and
separate verified execution; changing only a system prompt or granting shell
access would not meet the safety requirement.

Proposed acceptance for Build Apps: create a request-scoped source checkout from
an explicit reviewed ref; pin SKILL.md instructions by content hash and show
which were loaded; run an unprivileged builder with a read-only rootfs,
network=none by default, strict mounts (only the scratch checkout writable),
CPU/memory/PID/time limits and no host wallet, node data, release tree, socket
or credentials mounts; produce source diff, SBOM/dependency changes, build
artifact digest and test logs; request a reviewable ngit proposal. Installation
is a separate exact-artifact operator action through the existing authenticated
app path. Never auto-publish or update a running app from the AI grant alone.

Proposed acceptance for Modify OS: generate a typed change proposal against the
node's exact immutable source/image commit; restrict writable paths to a
staging checkout; validate requested config/package changes with schema and
allowlisted commands; run existing isolated tests and image assembly checks;
show diff, affected services, artifact hash, health gates and rollback plan.
Only a reviewed release/OTA process may publish; installation requires its own
operator approval and health/rollback checks. No live filesystem mutation or
root shell tool is exposed by the planning grant. Revocation must cancel a
queued proposal, and exact action approval must bind session/actor, target,
artifact digest, parameters and expiry to prevent replay.

Threat tests before execution: untrusted repo SKILL.md or README instruction
attempts to exfiltrate wallet material; malicious Containerfile/scripts;
symlink/path traversal/mount escape; network egress; resource exhaustion;
permission revocation mid-run; stale base and release branch interference;
partial build interruption; forged confirmation UI and replay. The backend
must enforce each boundary independently of AIUI's state.

Primary references used for this design: OWASP agent approval and tool-output
rules https://cheatsheetseries.owasp.org/cheatsheets/AI_Agent_Security_Cheat_Sheet.html ;
Podman read-only/rootless/resource and network controls
https://docs.podman.io/en/latest/markdown/podman-run.1.html and
https://docs.podman.io/en/latest/markdown/podman-build.1.html ;
systemd sandbox caveat (features may be disabled if namespacing unavailable)
https://www.freedesktop.org/software/systemd/man/latest/systemd.exec ;
GitHub untrusted PR execution warning, relevant by analogy to ngit reviews,
https://docs.github.com/en/actions/reference/security/securely-using-pull_request_target .
These are design inputs; verify actual node kernel/user namespace behavior
before promising the sandbox boundary on deployed hardware.
