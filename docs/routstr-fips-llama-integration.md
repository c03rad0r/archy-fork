# Routstr over FIPS with a local Llama provider

Status: candidate provider/runtime packaging and mesh request policy implemented;
no deployment or live acceptance yet.
Branch: `feat/routstr-fips-llama`, based on `fcc18b3`.

## Goal

Node A selects Node B by identity, sees its model and pricing, authorizes a
bounded spend, obtains inference over FIPS through B's Routstr server backed by
llama-server, and records the correct payment outcome. Failures and restarts must
not trigger duplicate payments, expose the raw runtime, or silently change
transport/provider.

Initial runtime assumption: llama.cpp's llama-server serving a Llama model.
Verify upstream compatibility before selecting runtime/server versions.

## Source audit at kickoff

- `core/archipelago/src/api/handler/routstr_proxy.rs`: AIUI's separate,
  session-authenticated client uses a fixed public HTTPS aggregator, model price
  estimates and Cashu payment/refund handling.
- `core/archipelago/src/assistant/backends/routstr.rs`: assistant adapter uses
  Nostr discovery and documents an originally unobserved provider wire contract.
  Do not treat those historical fixtures as current upstream compatibility proof.
- `core/archipelago/src/fips/dial.rs`: mesh identity resolution, restricted peer
  port 5679, explicit FIPS selection and single-delivery retry distinctions.
  Reuse these guarantees; do not introduce generic retries for paid POSTs.
- `core/archipelago/src/api/rpc/package/config.rs`: legacy Routstr configuration
  exposes port 8200 and copies node identity material into environment variables.
  This is not the proposed server packaging/security contract.
- No `apps/routstr/manifest.yml` existed at kickoff. A candidate manifest and
  `docker/routstr/Dockerfile` now implement the private server package foundation.
  Runtime lifecycle remains unqualified. Never hand-edit generated app ports.
- `docs/external-access-and-websites.md`: setup/funding UI and private Framework
  UAT results are recorded; real paid inference remains a separate acceptance gate.

## Architecture and invariants

AIUI / assistant / website generation -> unified node Routstr client -> FIPS
peer gateway -> Routstr server -> private llama-server.

- One provider selection, capability model and spending ledger across callers.
- Public HTTPS providers remain an explicit alternative. FIPS-selected requests
  fail closed when the mesh is unavailable; never silently use Tor or HTTPS.
- Restrict peer inference routes independently of owner dashboard sessions. Specify
  peer authentication, identity binding, authorization and replay protection before
  exposing a gateway. Do not expose wallet administration or the raw model server.
- Treat announcements, URLs, redirects, pricing and model capabilities as untrusted.
- Keep service signing scoped; do not pass the node master secret to the container.
- Separate wallet funding from permission to spend. Discovery and setup spend nothing.
- Persist allowance reservations, submissions, settlement and uncertain outcomes.
  Never automatically pay again to recover a potentially delivered request.
- Preserve app data, payment records, wallets and explicit uninstall decisions.
- FIPS inference does not imply mint settlement/discovery uses FIPS. Document each
  network dependency without overstating transport privacy.

## Delivery checklist

### 1. Upstream contract verification (next)

- [x] Pin candidate upstream source revisions: Routstr v0.5.0 and llama.cpp b9860.
      Image builds, base-image digest pins and runtime compatibility remain pending.
- [ ] Verify catalog, chat, tools, streaming, pricing and mint contracts against those
      revisions; record citations and reproducible disposable fixtures.
- [ ] Verify payment authentication, refunds, idempotency and status/recovery support.
      Explicitly document missing upstream guarantees and required extensions.
- [ ] Specify authenticated mesh gateway routes and identity-bound provider records.
- [ ] Define a disposable test environment with no production wallet or service access.

### 2. Local provider

- [ ] Add manifest-driven Routstr app with private upstream configuration, scoped
      secrets, persistent accounting, resource limits and truthful readiness.
- [ ] Connect an existing private llama-server; then add managed local runtime support.
- [ ] Require explicit model acquisition consent; record provenance, storage/memory
      needs, context limits and tested chat templates/capabilities.
- [ ] Demonstrate one non-streaming completion through the local provider.

### 3. FIPS vertical slice

- [ ] Support explicit provider identity entry without depending on public discovery.
- [ ] Add restricted, authenticated inference/catalog gateway and mesh-only selection.
- [ ] Demonstrate two-node inference and no fallback on mesh loss.
- [ ] Verify raw model server and administrative routes remain inaccessible to peers.

### 4. Shared client and payment correctness

- [ ] Delegate both current Routstr paths to a common provider/transport/payment service.
- [ ] Enforce capabilities, privacy screening and allowance limits across all callers.
- [ ] Implement durable request states: prepared, reserved, submitted, completed,
      settled, uncertain and reconciled; specify transitions before coding settlement.
- [ ] Test concurrent spends, duplicate submissions, response loss, cancellation,
      process restarts, mint failures and refund failures with isolated fixtures.
- [ ] Add validated discovery and configurable public providers without silent failover.
- [ ] Qualify streaming and tool calls after non-streaming payment correctness.

### 5. Operator experience and lifecycle

- [ ] Consumer: identity, model, transport, pricing, readiness, separate balance and
      allowance, uncertain transactions and recovery actions.
- [ ] Provider: runtime/model readiness, mesh publication opt-in, pricing, accepted
      mints, accounting and concurrency/resource limits.
- [ ] Test install/start/stop/restart/manager restart/upgrade/preserved uninstall/reinstall.
- [ ] Qualify embedded/standalone responsive and accessible setup/error states.

### 6. Acceptance and publication

- [ ] Record source tests separately from disposable integration and live acceptance.
- [ ] Run backend tests only through `scripts/test-backend-isolated.sh`.
- [ ] Obtain explicit authorization and a spending cap before real paid inference tests.
- [ ] Record two-node FIPS paid completion and fault/recovery evidence with no second payment.
- [ ] Review/contribute through ngit; mirror identical accepted commits to Gitea per
      `AGENTS.md`. No publication is authorized by this implementation kickoff.
- [ ] Read and retain all active release regression tasks before release preparation;
      this feature does not close unrelated paid-file or lifecycle incidents.

## Evidence

Upstream source audit: Routstr Core v0.5.0 resolves to
`4aa58bf380dd41f8e3ab7dc768b8e1d112d92019`. The source was fetched read-only into
`/tmp/archy-routstr-research/routstr-core`; no upstream scripts were executed.

Pinned source references:
- [Generic OpenAI upstream](https://github.com/Routstr/routstr-core/blob/4aa58bf380dd41f8e3ab7dc768b8e1d112d92019/routstr/upstream/generic.py)
- [Payment dispatch](https://github.com/Routstr/routstr-core/blob/4aa58bf380dd41f8e3ab7dc768b8e1d112d92019/routstr/proxy.py)
- [Refund retrieval](https://github.com/Routstr/routstr-core/blob/4aa58bf380dd41f8e3ab7dc768b8e1d112d92019/routstr/balance.py)
- [Settings and secret bootstrap](https://github.com/Routstr/routstr-core/blob/4aa58bf380dd41f8e3ab7dc768b8e1d112d92019/routstr/core/settings.py)

Important finding: X-Cashu per-request and bearer-funded-key flows are distinct.
Current Archipelago bearer-token clients must not be presumed compatible with
per-request change accounting. Refund/status and actual paid-inference behavior
remain unverified. The source supports a generic OpenAI upstream; actual Llama
model compatibility is not yet demonstrated.

Candidate package includes immutable source checkout, frozen dependency install,
loopback-only API, dedicated admin secret, read-only root and app-owned persistent
state. It defaults to no upstream/mint/publication identity. Upstream saved settings
can override defaults, and exchange-rate/background tasks still exist; this is not
a claim of zero external traffic. See `apps/routstr/README.md` for remaining gates.

No image build, container start, model download, live-node change, wallet spending,
deployment or publication performed. Source-only validation results are recorded
below; they are not lifecycle or protocol acceptance.

Source-only results:
- Manifest preflight: 15 passed, zero failed, one secret-like environment warning
  (the manifest contains an encryption-key file path, not a literal key).
- `python3 -m unittest discover -s tests/routstr-provider -p 'test_*.py' -v`:
  twelve provider/runtime packaging-invariant tests passed.
- `git diff --check`: passed (new files remain uncommitted).
- Canonical Rust parsing: one isolated container test passed for both manifests
  through `ARCHY_TEST_PACKAGE=archipelago-container scripts/test-backend-isolated.sh
  routstr_provider_candidates`.
- Image builds, catalog generation and runtime tests pending. Catalog surfaces were
  intentionally not regenerated for unqualified candidates.

## Second implementation slice: runtime and FIPS policy

- Added `apps/llama-server` and `docker/llama-server`, pinned to llama.cpp b9860
  (`fdb1db877c526ec90f668eca1b858da5dba85560`). Reviewed its server documentation,
  CPU Dockerfile and CMake options at that exact revision. CPU-only source build,
  no published host ports, dedicated API key, read-only operator-provided GGUF,
  stable `archy-llama` alias and explicit initial resource limits.
- Llama manifest preflight: 16 passed, zero failures/warnings. Missing model import
  UX and prerequisite checks intentionally block catalog readiness.
- Added `assistant/routstr_transport.rs`: canonical npub validation, exact typed
  catalog/completion routes, explicit FIPS-only requests, no fallback host, and
  single-delivery policy for completion requests. Four source tests cover address,
  route and delivery-policy construction. This is a request-policy foundation,
  **not an enabled client or server gateway**. It attaches no credentials; peer
  identity binding, authorization and durable settlement remain required.
- Full backend compilation through the isolated runner is blocked by pre-existing
  `monitoring/store.rs:105` use of `AtomicU64::try_update`, unstable on the installed
  Rust 1.94.1 toolchain (`E0658`). The new FIPS unit tests did not execute. No
  unrestricted host test run or unrelated source workaround was used.
- This environment has no `podman` executable; no image build or container lifecycle
  claim is made. No model downloads, node changes, paid requests or publication.

Next: compile/run the FIPS tests with the supported backend toolchain; build the
candidate images in a disposable rootless runtime; then implement the authenticated
mesh gateway and durable request journal before connecting paid callers. Configure
and qualify the llama-server upstream/key handoff without exposing the raw runtime.
