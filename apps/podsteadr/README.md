# podsteadr — Nostr-native Podcasting & Livestreaming

Self-hosted, nostr-native podcast publishing and livestreaming. Log in with a
NIP-07 nostr identity (no passwords, no email), upload an mp4 to publish an
RSS 2.0 feed with Podcasting 2.0 lightning payment info, or go live via OBS
(RTMP) or the browser (WebRTC/WHIP) — the stream is announced on nostr as a
NIP-53 live event and viewers watch over HLS.

This is a four-container stack that installs, starts, stops and uninstalls as
one app:

| App | Manifest | Role |
|---|---|---|
| `podsteadr` | `apps/podsteadr/manifest.yml` | Fastify API + built Vue UI + RSS feeds |
| `podsteadr-mediamtx` | `apps/podsteadr-mediamtx/manifest.yml` | RTMP/WHIP ingest, HLS output, recording |
| `podsteadr-blossom` | `apps/podsteadr-blossom/manifest.yml` | BUD-02 sha256-addressed media blobs |
| `podsteadr-player` | `apps/podsteadr-player/manifest.yml` | Installable podcast player (PWA) with a FIPS gateway |

The app, mediamtx and blossom join a dedicated `podsteadr-net` bridge network
and resolve each other by short DNS aliases (`podsteadr-app`, `mediamtx`,
`blossom`). The player uses `pasta` networking instead (see FIPS below).

My Apps shows two cards: **podsteadr** (publishing) and **podsteadr player**
(listening). Blossom and MediaMTX are listed under Services.

## Building the Images

Source repositories are canonical ngit repositories:

- `nostr://npub1krldcq2laqxeslseue8uyk24vg6mhmv0ra6ldc52hyfwdx5azd8se5j65x/relay.ngit.dev/podsteadr`
- `nostr://npub1krldcq2laqxeslseue8uyk24vg6mhmv0ra6ldc52hyfwdx5azd8se5j65x/relay.ngit.dev/podsteadr-player`

`./apps/podsteadr/build-from-prototype.sh /path/to/podsteadr /path/to/podsteadr-player`
exports only the exact commits/tree hashes recorded by
`docker/podsteadr/prepare-source.sh` and
`docker/podsteadr-player/prepare-source.sh`. It applies the administrator,
Origin and lifecycle protections, copies the platform's canonical signer, and
uses digest-pinned base images. Podsteadr's runtime Debian packages come from a
dated snapshot; npm uses the committed lockfiles. The script retains source
contexts and image-ID receipts. It never builds arbitrary checkout contents.
The player source includes the FIPS gateway required by this manifest; its
proposal disposition and operator UI review remain separate release gates.

The image builder requires the pinned base images in local storage
(`--pull=never`). Pull those exact digests from their upstream repositories when
preparing a build machine. Local images are not sufficient for admission:
the actual pushed digest must be reviewed and included in the signed catalog.
`push-to-registry.sh` is an explicit publication helper and is used only with
release publication authority. It records pushed image digests.

Podsteadr administration is bound to existing user Nostr identities through
`{{NODE_IDENTITY_PUBKEYS}}`. If no eligible identity exists, installation stops
with the Web5 → Identities setup instruction. An arbitrary first visitor cannot
claim administration. An existing administrator and persistent server identity
are preserved on reinstall and restart.

## FIPS mesh

Installing the stack opens 8095 (feeds/UI), 8097 (player) and 8098 (media)
through the fips0 firewall: `scripts/generate-app-catalog.py` writes them into
`core/archipelago/src/fips/app_ports.rs` from the manifests' `interfaces`.

- **Feeds**: podsteadr notices a feed being fetched as
  `http://<npub>.fips:8095/...` and writes mesh URLs into it — the feed's own
  link, and `http://<npub>.fips:8098/<sha256>` for media on this node's blossom.
  Media on other blossom servers is left as stored.
- **Player, opened over the mesh** (`http://<npub>.fips:8097/`): fetches
  `.fips` feeds and media directly over the device's own FIPS connection.
- **Player, opened by LAN address or over HTTPS**: a browser can't speak FIPS,
  so the player sends `.fips` requests to its own `/fips/` gateway, which
  fetches them over the node's FIPS link. The gateway passes only podsteadr
  feeds/catalogs (8095) and blossom blobs (8098) on `npub….fips` hosts,
  GET/HEAD only. It computes each host's mesh address from the npub
  (`fd` + first 15 bytes of sha256(pubkey)), so it needs IPv6 egress to the
  mesh but no DNS — hence `network: pasta`: podman's IPv4-only bridge networks
  can't reach FIPS addresses.

## Ports

See `apps/PORTS.md`. Summary: 8095 (web UI/API/RSS), 1935 (RTMP), 8889
(WebRTC/WHIP), 8189/udp (WebRTC ICE), 8890 (HLS), 8098 (Blossom), 8097
(player).

All of podsteadr's ports are `auth: none` — this is a public podcast/livestream
server, not a private personal app; RSS feeds, HLS playback, and blob reads
must stay reachable by third-party clients with no Archipelago session, and
the app enforces its own NIP-98 signed-request auth for sensitive routes and
per-stream secret keys for RTMP/WHIP publish. See the `auth_rationale` on each
port mapping.

## Nostr Identity

podsteadr's frontend vendors a copy of Archipelago's `nostr-provider.js` shim
and references it directly from `index.html` (its Fastify server isn't the
nginx-served SPA shape the platform auto-patches — see "Nostr Signer Bridge"
in `docs/app-developer-guide.md`). `apps/podsteadr/manifest.yml` declares a
`post_install` hook that stages the canonical
`/opt/archipelago/web-ui/nostr-provider.js` in a dedicated tmpfs and atomically
publishes it into `/data` after server health and existing-identity checks.
The writable copy is served ahead of the image's fallback copy on every
install/reinstall. The hook never creates or replaces a server identity.

Managed first startup allows the dependency's empty `recordings/` directory.
Other existing application data, an invalid identity marker, or a missing
established key stops startup without regenerating identity. A durable public-key
marker is repaired only from a valid existing key. Source tests and disposable
package tests do not replace actual managed installation acceptance.

The manifest trusts the node's exact LAN-IP and mDNS HTTP origins for login and
mutations. FIPS/Tor/custom aliases require explicitly configured origins; Host
and forwarded headers cannot expand that list. HTTPS embedding of a direct HTTP
app still requires separate browser/device acceptance.

## Data

- `/var/lib/archipelago/podsteadr` — SQLite DB, server's own nostr key,
  covers, and (read-only here) shared stream recordings.
- `/var/lib/archipelago/podsteadr/recordings` — stream recordings (writable
  by `podsteadr-mediamtx`, read-only for `podsteadr`), 7-day retention.
- `/var/lib/archipelago/podsteadr-blossom/data` — media blobs.

## Known gotchas

See the podsteadr repo's `docs/STATUS.md` for the full list (blossom 6.x
pruning rules and the 4.x size-repair step on upgrade, split-horizon
blossom URL, MediaMTX has no shell so status is polled not hooked, standard
vs. low-latency HLS). The blossom and mediamtx config files embedded in
`apps/podsteadr-blossom/manifest.yml` / `apps/podsteadr-mediamtx/manifest.yml`
already carry the load-bearing ones inline as comments.
