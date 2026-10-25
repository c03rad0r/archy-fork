# Routstr provider — development candidate

This is the local-server foundation of
[`docs/routstr-fips-llama-integration.md`](../../docs/routstr-fips-llama-integration.md).
It is **not yet lifecycle-qualified, catalog-published, or a working FIPS gateway**.
Do not install it over an existing Routstr wallet/database to test it.

## Package boundary

- Builds Routstr Core v0.5.0 at immutable source commit
  `4aa58bf380dd41f8e3ab7dc768b8e1d112d92019`, using its frozen uv dependency lock.
- Upstream's image workflow publishes moving `latest` images; we therefore build
  from reviewed source instead of inventing an upstream versioned image tag.
  Base-image digest pinning and a production image build remain acceptance gates.
- Host API binds only `127.0.0.1:8200`. `auth: local` prevents the app gate from
  opening external listeners. There is deliberately no browser launch interface.
- Root filesystem is read-only; `/data` contains the database, encryption key,
  relative `.wallet` directory and logs. `/tmp` is disposable.
- A dedicated generated admin secret enters through Podman secrets. No appliance
  Nostr private key is copied. Admin credential UI is not wired yet.
- Fresh defaults configure no upstream, trusted mint, payout destination, Nostr
  identity or publication address. Analytics and upstream 5xx retries are disabled.
- Upstream persisted settings override several environment defaults. These defaults
  are **not** an enforcement boundary for existing data or admin configuration.
- Upstream starts exchange-rate/background tasks; disabled pricing refresh does
  **not** establish zero external traffic. Runtime egress qualification is pending.
- TCP health means the API listener is up, not that inference/payments are ready.

## llama-server connection contract

The reviewed upstream `GenericUpstreamProvider` accepts an OpenAI-compatible base
URL and optional API key. The initial target is llama.cpp's `llama-server`:

- provider base URL points at the private runtime's `/v1` API;
- fetch `/v1/models`, then explicitly import/enable the chosen model and pricing;
- enforce a stable model alias and bounded context/output/concurrency;
- verify `usage` token accounting and the actual model's chat template;
- do not advertise tool/streaming support until tested with that model;
- keep the raw runtime off external listeners and give it a dedicated upstream key.

A candidate managed runtime now lives in `apps/llama-server`; its source build
and lifecycle still need qualification. Private network isolation, configuration
RPC/key handoff and model acquisition UI are still to be implemented. There is
intentionally no automatic model download or default cloud upstream. Merely sharing `archy-net` does not
isolate the runtime from other installed apps; that is a remaining security gate.

## Payment compatibility blocker

At the pinned revision, `routstr/proxy.py` selects distinct `x-cashu` per-request
and `authorization` funded-key branches. The existing Archipelago adapters use
bearer Cashu tokens while expecting response-header change. Do not declare them
compatible without testing the selected payment mode, persisted request identity,
refund endpoint and net-cost settlement end to end.

Upstream `routstr/balance.py` has persisted refund retrieval and pending outcomes;
`routstr/upstream/base.py` emits millisatoshi cost headers. Neither is evidence
that an ambiguous completion can safely be resubmitted. Recovery must not issue
another payment or inference request by default.

## Source-only checks

From the repository root:

```sh
bash scripts/validate-app-manifest.sh apps/routstr/manifest.yml
python3 -m unittest discover -s tests/routstr-provider -p 'test_*.py' -v
```

These tests do not build/start containers, contact a provider, or touch wallets.
For future disposable builds, use `docker/routstr` as the build context. For node
packaging the manifest references `/opt/archipelago/docker/routstr`, following the
normal runtime payload contract. Do not stage this on a live node for acceptance
without an explicit test plan and isolated data.
