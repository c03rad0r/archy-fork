//! Update system: check for updates, download deltas, apply with rollback.

use anyhow::{ensure, Context, Result};
use chrono::Timelike;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::fs;
use tracing::{debug, info, warn};

mod architecture;
mod public_admission;
pub(crate) use public_admission::{
    admit_legacy_startup, initialize_runtime as initialize_public_runtime,
    managed_runtime as public_runtime_managed,
};

/// Live download progress counters. Updated by download_component_resumable
/// as bytes arrive and read by the update.status RPC so the UI can show
/// a real progress bar instead of a fake creep. Global because the
/// download runs in one place at a time; no need for per-handler state.
pub static DOWNLOAD_BYTES: AtomicU64 = AtomicU64::new(0);
pub static DOWNLOAD_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Set true to ask the in-flight download loop to bail out at the next
/// chunk boundary. Read via `is_canceled`; reset at the start of every
/// `download_update` run. Also flipped by the `cancel_download` RPC.
pub static DOWNLOAD_CANCEL: AtomicBool = AtomicBool::new(false);
/// Monotonic ms timestamp of the last time DOWNLOAD_BYTES advanced.
/// Lets `update.status` flag a download as "stalled" when no bytes have
/// arrived for a while, so the UI can offer a Cancel button with more
/// confidence than "looks stuck at 0%".
pub static DOWNLOAD_PROGRESS_AT: AtomicU64 = AtomicU64::new(0);

/// Serializes the mutating update operations (download, apply, and the
/// staging wipe in cancel). The .198 v1.7.103 bricking (2026-07-18) was
/// exactly this race: two concurrent `update.download` RPCs shared one
/// staging file, a cancel wiped staging mid-flight, a third download began
/// re-filling it, and `apply_update` mv'd the 3-second-old 17MB partial of
/// a 49MB binary into /usr/local/bin → SEGV boot loop. Writers take this
/// via `try_lock` so a concurrent caller gets an explicit "already running"
/// error instead of silently interleaving.
static UPDATE_OP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn is_canceled() -> bool {
    DOWNLOAD_CANCEL.load(Ordering::Relaxed)
}

/// Parse "MAJOR.MINOR.PATCH[-suffix]" into a tuple; suffix is ignored.
/// Returns None if the numeric portion can't be parsed — callers should
/// fall back to string comparison in that case so we don't silently
/// mis-rank versions we don't understand.
fn parse_version_triple(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.split('-').next().unwrap_or(v);
    let mut parts = core.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    let patch: u32 = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// Is `candidate` strictly newer than `current`? Used to guard against
/// the manifest offering a version we've already passed (e.g. a stale
/// cached manifest or a node that sideloaded past the manifest's
/// latest). Falls back to string inequality if either version doesn't
/// parse, preserving the old behaviour for unusual version strings.
fn is_newer(candidate: &str, current: &str) -> bool {
    match (
        parse_version_triple(candidate),
        parse_version_triple(current),
    ) {
        (Some(a), Some(b)) => a > b,
        _ => candidate != current,
    }
}

/// Primary OTA origin. Named host over TLS rather than the bare IP it used
/// to be: the IP pinned the fleet to one machine and one plaintext port, so
/// moving or fronting the origin meant an OTA to change where OTAs come
/// from — the one update you cannot ship if the origin is unreachable. The
/// signature is what establishes trust (see `trust::anchor`), not the
/// transport, but HTTPS also stops a network observer seeing which version
/// a node runs.
#[cfg(not(target_arch = "aarch64"))]
const DEFAULT_UPDATE_MANIFEST_URL: &str =
    "https://source.archipelago-foundation.org/lfg2025/archy/raw/branch/main/releases/manifest.json";
#[cfg(target_arch = "aarch64")]
const DEFAULT_UPDATE_MANIFEST_URL: &str =
    "https://source.archipelago-foundation.org/lfg2025/archy/raw/branch/main/releases/manifest-arm64.json";

// The previous IP-based origin (http://146.59.87.168:3000/…) was an automatic
// DNS/TLS-broken fallback until 2026-08-11, when bare-IP origins were retired
// from the update registry. `load_mirrors` strips it from saved lists by host.
const UPDATE_STATE_FILE: &str = "update_state.json";
const SIGNED_MANIFEST_FILE: &str = "update-manifest.signed.json";
const UPDATE_MIRRORS_FILE: &str = "update-mirrors.json";
/// Marker written by apply_update() just before the service restart and
/// consumed by verify_pending_update() in the NEW binary's startup path.
/// If present, the new binary probes the frontend; if the probe fails,
/// rollback_update() runs and the service restarts on the old binary.
/// Closes the "OTA broke nginx fleet-wide with no auto-rollback" failure
/// mode from 2026-04-22 (v1.7.38/39 tarball-perms bug).
const PENDING_VERIFY_FILE: &str = "update-pending-verify.json";
/// Probe timeout for the frontend health check (total time including
/// retries). Generous: the new binary has to come fully up, health
/// monitor settles, nginx has to re-read any snippet changes. 90s is
/// comfortably longer than the slowest observed startup.
const PENDING_VERIFY_WINDOW_SECS: u64 = 90;
/// If the marker is older than this on read, treat it as stale and
/// delete without probing. Guards against a node that somehow failed
/// to run verification at all (e.g. crashed during startup) from
/// spontaneously rolling back days later when the user reboots.
const PENDING_VERIFY_MAX_AGE_SECS: i64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateMirror {
    /// Full URL to `manifest.json`. Download URLs in the fetched
    /// manifest are origin-rewritten to match this URL's scheme+host+
    /// port, so hitting a mirror pulls its components from the same
    /// mirror rather than whatever absolute host the publisher baked in.
    pub url: String,
    /// Human-readable label for the UI ("Server 1", "Home VPS", …).
    #[serde(default)]
    pub label: String,
}

fn mirrors_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(UPDATE_MIRRORS_FILE)
}

fn default_mirrors() -> Vec<UpdateMirror> {
    vec![
        UpdateMirror {
            url: DEFAULT_UPDATE_MANIFEST_URL.to_string(),
            label: "Archipelago Foundation".to_string(),
        },
        // The bare-IP plain-HTTP twin of the entry above was retired as a
        // default on 2026-08-11 (operator decision: no bare-IP origins in the
        // update registry). Its DNS/TLS-broken recovery value is accepted as
        // lost; the manifest signature was always what protected the update,
        // never the transport. `load_mirrors` strips it from saved lists.
    ]
}

/// Load the operator-configured mirror list. Returns defaults if the
/// file doesn't exist yet, so a node OTA'd from a pre-mirrors release
/// starts with the current default mirrors available without any
/// manual config.
///
/// Migration: any default mirror URL that isn't already in the saved
/// list gets appended at the end. This lets us add new default mirrors
/// (e.g. a new Server 3) and have them appear on existing nodes after
/// an update, without requiring manual config edits. Explicit removals
/// stick — once an operator removes a URL it stays gone unless it's
/// later re-added to defaults.
pub async fn load_mirrors(data_dir: &Path) -> Result<Vec<UpdateMirror>> {
    let path = mirrors_path(data_dir);
    if !path.exists() {
        return Ok(default_mirrors());
    }
    let bytes = fs::read(&path)
        .await
        .with_context(|| format!("read {}", path.display()))?;
    let mut list: Vec<UpdateMirror> =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    if list.is_empty() {
        return Ok(default_mirrors());
    }

    // One-time migrations: drop decommissioned release servers that may be
    // baked into existing nodes' saved mirror lists. Strip them on load so
    // we don't spend seconds per install timing out against a dead/stale host.
    //   - 23.182.128.160: Hetzner VPS, decommissioned 2026-04-23.
    //   - git.tx1138.com: retired as a release server 2026-06-13 — its main
    //     branch had diverged and stopped receiving releases, so it only
    //     ever served a stale manifest as the secondary mirror.
    // Exception to the usual "explicit removals stick" rule: the user never
    // chose to add these — they were defaults.
    //   - 146.59.87.168: the release server's own bare-IP HTTP twin, retired
    //     as a default 2026-08-11 — same host as the named origin, so it
    //     provided no redundancy, only a plain-HTTP path the operator no
    //     longer wants advertised in the update registry.
    let before = list.len();
    list.retain(|m| {
        !m.url.contains("23.182.128.160")
            && !m.url.contains("git.tx1138.com")
            && !m.url.contains("146.59.87.168")
    });
    let mut changed = list.len() != before;

    // Merge in any default URLs the saved config is missing.
    let known: std::collections::HashSet<String> = list.iter().map(|m| m.url.clone()).collect();
    let defaults = default_mirrors();
    for def in &defaults {
        if !known.contains(&def.url) {
            list.push(def.clone());
            changed = true;
        }
    }
    let before_order: Vec<String> = list.iter().map(|m| m.url.clone()).collect();
    force_ovh_update_primary(&mut list);
    changed = changed || before_order != list.iter().map(|m| m.url.clone()).collect::<Vec<_>>();
    if changed {
        if let Err(e) = save_mirrors(data_dir, &list).await {
            warn!("Failed to persist migrated update-mirrors list: {e:#}");
        }
    }
    Ok(list)
}

fn force_ovh_update_primary(list: &mut Vec<UpdateMirror>) {
    let defaults = default_mirrors();
    for def in &defaults {
        if !list.iter().any(|m| m.url == def.url) {
            list.push(def.clone());
        }
    }
    for mirror in list.iter_mut() {
        if mirror.url == DEFAULT_UPDATE_MANIFEST_URL {
            mirror.label = "Archipelago Foundation".to_string();
        }
    }
    // Named origin first, anything the operator added after that. Ordering
    // matters: the list is tried in order, so a stale entry sitting first
    // costs a timeout on every check.
    list.sort_by_key(|m| match m.url.as_str() {
        u if u == DEFAULT_UPDATE_MANIFEST_URL => 0,
        _ => 1,
    });
}

pub async fn save_mirrors(data_dir: &Path, mirrors: &[UpdateMirror]) -> Result<()> {
    fs::create_dir_all(data_dir)
        .await
        .with_context(|| format!("mkdir {}", data_dir.display()))?;
    let path = mirrors_path(data_dir);
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(mirrors).context("serialize mirrors")?;
    fs::write(&tmp, json)
        .await
        .with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &path)
        .await
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

// ─── Update/app fetch source (origin vs DHT swarm) ──────────────────────────
//
// User-selectable per node, persisted in `data_dir/update-source.json`. This is
// the live-testing switch: keep `Origin` (default) to pull releases/app blobs
// purely over HTTP from the configured mirrors — the known-good path — or flip
// to `Swarm` on a test node to exercise the DHT (iroh swarm-assist), knowing the
// origin still always wins as fallback. Independent of the compile-time
// `iroh-swarm` feature and the `swarm_enabled` config: if the swarm engine isn't
// present, `Swarm` simply has no peers to consult and behaves like `Origin`.

const UPDATE_SOURCE_FILE: &str = "update-source.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UpdateSource {
    /// HTTP origin/mirrors only. The safe default and the universal fallback.
    #[default]
    Origin,
    /// Try DHT swarm peers first for content-addressed blobs, origin always wins.
    Swarm,
}

fn default_true() -> bool {
    true
}

/// Node-level swarm preferences, persisted together in `update-source.json`.
/// Two independent switches:
///  - `source`: where THIS node fetches (origin vs swarm). Default origin.
///  - `provide_dht`: whether this node SEEDS/serves blobs to peers. Default on
///    (opt-out) so the swarm has providers; nodes that don't want to serve can
///    turn it off without affecting how they fetch.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct SwarmPrefs {
    #[serde(default)]
    source: UpdateSource,
    #[serde(default = "default_true")]
    provide_dht: bool,
}

impl Default for SwarmPrefs {
    fn default() -> Self {
        Self {
            source: UpdateSource::default(),
            provide_dht: true,
        }
    }
}

fn update_source_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(UPDATE_SOURCE_FILE)
}

async fn load_swarm_prefs(data_dir: &Path) -> SwarmPrefs {
    match fs::read_to_string(update_source_path(data_dir)).await {
        Ok(s) => serde_json::from_str::<SwarmPrefs>(&s).unwrap_or_default(),
        Err(_) => SwarmPrefs::default(),
    }
}

async fn save_swarm_prefs(data_dir: &Path, prefs: &SwarmPrefs) -> Result<()> {
    fs::create_dir_all(data_dir)
        .await
        .with_context(|| format!("mkdir {}", data_dir.display()))?;
    let path = update_source_path(data_dir);
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(prefs).context("serialize swarm prefs")?;
    fs::write(&tmp, json)
        .await
        .with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &path)
        .await
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

/// Load the node's selected fetch source. Missing/corrupt file → `Origin`.
pub async fn load_update_source(data_dir: &Path) -> UpdateSource {
    load_swarm_prefs(data_dir).await.source
}

/// Persist the node's selected fetch source (preserving `provide_dht`).
pub async fn save_update_source(data_dir: &Path, source: UpdateSource) -> Result<()> {
    let mut prefs = load_swarm_prefs(data_dir).await;
    prefs.source = source;
    save_swarm_prefs(data_dir, &prefs).await
}

/// Whether this node seeds/serves blobs to peers. Default true (opt-out).
pub async fn load_provide_dht(data_dir: &Path) -> bool {
    load_swarm_prefs(data_dir).await.provide_dht
}

/// Persist whether this node provides to the swarm (preserving `source`).
pub async fn save_provide_dht(data_dir: &Path, provide: bool) -> Result<()> {
    let mut prefs = load_swarm_prefs(data_dir).await;
    prefs.provide_dht = provide;
    save_swarm_prefs(data_dir, &prefs).await
}

/// Parse a manifest URL and return its `scheme://host[:port]` prefix.
/// Used by `rewrite_manifest_origins` so a manifest fetched from a
/// mirror points component downloads back at the same mirror rather
/// than whatever absolute URL the publisher baked in.
fn manifest_origin(manifest_url: &str) -> Option<String> {
    let rest = manifest_url
        .strip_prefix("https://")
        .map(|r| ("https", r))
        .or_else(|| manifest_url.strip_prefix("http://").map(|r| ("http", r)))?;
    let (scheme, after_scheme) = rest;
    let host_and_port = after_scheme.split('/').next()?;
    if host_and_port.is_empty() {
        return None;
    }
    Some(format!("{}://{}", scheme, host_and_port))
}

/// Rewrite every component `download_url` so its origin matches the
/// manifest URL we just fetched. Preserves the path portion (which is
/// consistent across mirrors — every gitea serves `/lfg2025/archy/raw/…`).
/// Leaves URLs with a different path shape untouched (some operator
/// might mirror with a custom layout; in that case we don't guess).
fn rewrite_manifest_origins(manifest: &mut UpdateManifest, manifest_url: &str) {
    let Some(new_origin) = manifest_origin(manifest_url) else {
        return;
    };
    for c in manifest.components.iter_mut() {
        if let Some(orig_origin) = manifest_origin(&c.download_url) {
            if orig_origin != new_origin {
                let path = c.download_url.trim_start_matches(&orig_origin).to_string();
                c.download_url = format!("{}{}", new_origin, path);
            }
        }
    }
}

/// Require the pinned release-root signature before interpreting any OTA metadata.
/// Verify the raw JSON so unknown fields remain covered by the signature.
fn parse_and_verify_manifest(raw: serde_json::Value) -> Result<(UpdateManifest, bool)> {
    anyhow::ensure!(
        matches!(
            crate::trust::verify_detached(&raw).context("manifest signature")?,
            crate::trust::SignatureStatus::Verified { anchored: true, .. }
        ),
        "Updates require a signed release manifest anchored to the release root"
    );
    architecture::validate_document(&raw, std::env::consts::ARCH)?;
    let manifest: UpdateManifest = serde_json::from_value(raw).context("parse update manifest")?;
    validate_os_release(&manifest)?;
    Ok((manifest, true))
}

/// Mutable status fields and `manifest_signed` are not authentication evidence.
/// Recheck the original signed document and bind every effective field to it,
/// permitting only the established transport-origin rewrite for mirrors.
fn authenticated_state_manifest(state: &UpdateState) -> Result<UpdateManifest> {
    let raw = state
        .manifest_document
        .clone()
        .context("Updates require a signed release manifest; check for updates again")?;
    let (mut authenticated, _) = parse_and_verify_manifest(raw)?;
    if let Some(mirror) = &state.manifest_mirror {
        rewrite_manifest_origins(&mut authenticated, mirror);
    }
    let offered = state
        .available_update
        .as_ref()
        .context("Update manifest missing from state")?;
    anyhow::ensure!(
        serde_json::to_value(&authenticated)? == serde_json::to_value(offered)?,
        "Update state differs from its signed release manifest; check for updates again"
    );
    Ok(authenticated)
}

/// Which manifest URL to try FIRST — operator override via env wins,
/// otherwise the first entry in the mirrors list, otherwise the hard
/// default. Callers that need the full mirror walk should use
/// `load_mirrors` directly.
fn update_manifest_url() -> String {
    std::env::var("ARCHIPELAGO_UPDATE_URL")
        .unwrap_or_else(|_| DEFAULT_UPDATE_MANIFEST_URL.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_update: Option<OsUpdateRequirement>,
    pub version: String,
    pub release_date: String,
    pub changelog: Vec<String>,
    pub components: Vec<ComponentUpdate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OsUpdateRequirement {
    pub version: u32,
    pub plan_sha256: String,
}

const OS_PLAN_COMPONENT: &str = "os-update-plan.json";

fn validate_os_release(manifest: &UpdateManifest) -> Result<()> {
    let plans: Vec<_> = manifest
        .components
        .iter()
        .filter(|c| c.name == OS_PLAN_COMPONENT)
        .collect();
    match &manifest.os_update {
        None => anyhow::ensure!(
            plans.is_empty(),
            "OS plan lacks authenticated manifest requirement"
        ),
        Some(os) => {
            let bound = os.version == 1
                && plans.len() == 1
                && plans[0].sha256 == os.plan_sha256
                && plans[0].new_version == manifest.version;
            anyhow::ensure!(bound, "OS plan must match the signed release component; obtain a corrected signed release");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentUpdate {
    pub name: String,
    pub current_version: String,
    pub new_version: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
    /// DHT Phase 1: BLAKE3 content address (bare hex or `"blake3:<hex>"`), the
    /// iroh-native, range-verifiable hash. Optional during the migration
    /// window — when present it is verified ALONGSIDE the mandatory SHA-256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum UpdateSchedule {
    Manual,
    #[default]
    DailyCheck,
    AutoApply,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateState {
    pub current_version: String,
    pub last_check: Option<String>,
    pub available_update: Option<UpdateManifest>,
    pub update_in_progress: bool,
    pub rollback_available: bool,
    /// Fresh projection from the privileged application owner, never cached authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_prerequisites: Option<serde_json::Value>,
    /// Read-only projection from the live public owner. Never load it from disk.
    #[serde(skip)]
    pub application_transaction: Option<serde_json::Value>,
    #[serde(default)]
    pub schedule: UpdateSchedule,
    /// URL of the mirror whose manifest populated `available_update`.
    /// Surfaces in the UI so operators can tell at a glance which mirror
    /// their node actually hit (vs. just which is configured primary).
    #[serde(default)]
    pub manifest_mirror: Option<String>,
    /// Informational UI status only; authentication is rechecked from the document.
    #[serde(default)]
    pub manifest_signed: bool,
    /// Original signed JSON, retained before URL rewriting or typed deserialization.
    /// Old state without this evidence must be rediscovered before download/apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_document: Option<serde_json::Value>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            last_check: None,
            available_update: None,
            update_in_progress: false,
            rollback_available: false,
            schedule: UpdateSchedule::DailyCheck,
            manifest_mirror: None,
            manifest_signed: false,
            manifest_document: None,
            runtime_prerequisites: None,
            application_transaction: None,
        }
    }
}

/// Marker written by apply_update() just before the service restart and
/// consumed by verify_pending_update() in the NEW binary's startup path.
/// See PENDING_VERIFY_FILE for the full rationale — this is the hook
/// that turns "nginx 500 on every page after OTA" from an unrecoverable
/// field incident into an automatic rollback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingVerification {
    /// RFC3339 timestamp of the apply that wrote this marker.
    pub applied_at: String,
    /// Version we just applied (what the NEW binary should be running).
    pub new_version: String,
    /// Version the outgoing binary was running (what we roll back to).
    pub previous_version: String,
    /// Unix epoch seconds after which the probe should give up and
    /// trigger rollback. Prevents a probe from retrying forever if e.g.
    /// nginx is totally wedged.
    pub deadline_ts: i64,
}

async fn write_pending_verification(data_dir: &Path, marker: &PendingVerification) -> Result<()> {
    let path = data_dir.join(PENDING_VERIFY_FILE);
    let data = serde_json::to_string_pretty(marker).context("serialize pending-verify marker")?;
    fs::write(&path, data)
        .await
        .with_context(|| format!("write pending-verify marker to {}", path.display()))?;
    Ok(())
}

async fn read_pending_verification(data_dir: &Path) -> Option<PendingVerification> {
    let path = data_dir.join(PENDING_VERIFY_FILE);
    let data = fs::read_to_string(&path).await.ok()?;
    serde_json::from_str(&data).ok()
}

async fn clear_pending_verification(data_dir: &Path) {
    let path = data_dir.join(PENDING_VERIFY_FILE);
    let _ = fs::remove_file(&path).await;
}

/// Probe the local frontend through nginx. Returns Ok(()) on the first
/// response that's 2xx or 3xx; errors on timeout / connection refused /
/// any 4xx/5xx. `accept_self_signed` because nodes use a self-signed
/// cert the reqwest default root-set doesn't trust.
async fn probe_frontend_once() -> Result<()> {
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .context("build probe client")?;
    // Prefer HTTPS since that's the failure mode we're catching (nginx
    // 500 on the PWA). HTTP usually redirects to HTTPS and would mask
    // the bug. BUT not every node binds 443 on loopback (.116 serves
    // plain HTTP; 443 there belongs to tailscale) — on a *connect*
    // error, fall back to HTTP so a healthy node isn't "verified" into
    // a rollback. An HTTP error status stays fatal on whichever scheme
    // answered.
    let resp = match client.get("https://127.0.0.1/").send().await {
        Ok(resp) => resp,
        Err(e) if e.is_connect() => client
            .get("http://127.0.0.1/")
            .send()
            .await
            .context("probe GET http://127.0.0.1/ (https not bound on loopback)")?,
        Err(e) => return Err(e).context("probe GET https://127.0.0.1/"),
    };
    let status = resp.status();
    if status.is_success() || status.is_redirection() {
        return Ok(());
    }
    anyhow::bail!("frontend probe returned HTTP {}", status);
}

/// Probe the backend RPC API through nginx. An unauthenticated call is
/// EXPECTED to get 401/403 — any such response proves the Rust HTTP stack
/// is alive behind nginx. 5xx (backend dead → nginx 502), 404 (proxy
/// misroute), or connection errors mean the API is down even though the
/// static frontend may still serve — exactly the failure mode the plain
/// `GET /` probe waved through.
async fn probe_backend_once() -> Result<()> {
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .context("build probe client")?;
    let body = serde_json::json!({ "method": "update.status" });
    let resp = match client
        .post("https://127.0.0.1/rpc/v1")
        .json(&body)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(e) if e.is_connect() => client
            .post("http://127.0.0.1/rpc/v1")
            .json(&body)
            .send()
            .await
            .context("probe POST http://127.0.0.1/rpc/v1 (https not bound on loopback)")?,
        Err(e) => return Err(e).context("probe POST https://127.0.0.1/rpc/v1"),
    };
    let status = resp.status();
    if status.is_server_error() || status == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!("backend RPC probe returned HTTP {}", status);
    }
    Ok(())
}

/// Probe that the rootless container runtime is reachable from the new
/// binary (uid mapping / podman socket intact after the swap). A healthy
/// node answers `podman ps` in well under a second.
async fn probe_container_runtime_once() -> Result<()> {
    let out = tokio::process::Command::new("podman")
        .args(["ps", "--format", "{{.Names}}"])
        .output()
        .await
        .context("spawn podman ps")?;
    if !out.status.success() {
        anyhow::bail!(
            "podman ps exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Called from main.rs startup. If a pending-verification marker is
/// present, verify the node actually works on the new version — binary
/// version matches the marker, frontend serves, backend RPC answers,
/// rootless podman is reachable. On failure, trigger rollback and
/// restart the service so the OLD binary boots.
///
/// This is the "post-OTA auto-rollback" guardrail. If ANY problem in
/// the new version takes down the PWA (bad tarball perms as in v1.7.38,
/// a broken service worker, a missing asset, a backend panic on first
/// boot), the node self-heals back to the previous working state
/// without SSH intervention.
pub async fn verify_pending_update(data_dir: &Path) {
    // D09 admission is independent of the legacy marker. The external owner
    // installs the pair and survives our death; retain all legacy evidence and
    // send only a failure notice from this invocation.
    match crate::d09_lifecycle::inspect().await {
        Ok(status) if status.state == "NO_D09_TRANSACTION" => {}
        Ok(status) if status.state == "PENDING" => {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            let deadline = std::time::Instant::now()
                + std::time::Duration::from_secs(PENDING_VERIFY_WINDOW_SECS);
            while std::time::Instant::now() < deadline {
                if probe_frontend_once().await.is_ok()
                    && probe_backend_once().await.is_ok()
                    && probe_container_runtime_once().await.is_ok()
                {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
            if let Err(error) = crate::d09_lifecycle::recover("automatic").await {
                tracing::error!(error = %error, "D09 post-start failure notice was not accepted");
            }
            return;
        }
        // Fresh authenticated COMPLETE needs no marker cleanup here. Unknown
        // continuity and conflicts must also preserve every recovery artifact.
        _ => return,
    }
    let marker = match read_pending_verification(data_dir).await {
        Some(m) => m,
        None => return, // No update pending; nothing to verify.
    };

    // Guard against a marker left behind by some earlier crash path —
    // don't want a user who reboots days later to suddenly get
    // rolled back because the marker was never cleared.
    let applied_at = chrono::DateTime::parse_from_rfc3339(&marker.applied_at);
    if let Ok(ts) = applied_at {
        let age = chrono::Utc::now() - ts.with_timezone(&chrono::Utc);
        if age.num_seconds() > PENDING_VERIFY_MAX_AGE_SECS {
            tracing::warn!(
                age_secs = age.num_seconds(),
                "pending-verify marker is stale, clearing without probing"
            );
            clear_pending_verification(data_dir).await;
            return;
        }
    }

    info!(
        new_version = %marker.new_version,
        previous_version = %marker.previous_version,
        "Post-OTA verification: probing frontend, backend RPC, and container runtime"
    );

    // Binary identity check: if the running binary's version isn't the one
    // the marker says we applied, the swap silently failed (or half-applied
    // — new frontend with old binary). Deterministic, so no retry loop:
    // fall through straight to rollback to restore a matched pair.
    let running = env!("CARGO_PKG_VERSION");
    let mut attempt = 0u32;
    let mut last_err: Option<String> = None;
    let version_ok = running == marker.new_version;
    if !version_ok {
        last_err = Some(format!(
            "running binary is {} but marker says {} was applied — binary swap failed",
            running, marker.new_version
        ));
    } else {
        // Give the new service time to bind its listeners + nginx to
        // pick up any config changes. 15s matches what we observed on
        // .116 during the v1.7.40 rollout recovery.
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;

        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(PENDING_VERIFY_WINDOW_SECS);

        while std::time::Instant::now() < deadline {
            attempt += 1;
            // All three must pass in the same attempt: static frontend via
            // nginx, backend RPC liveness, and rootless-podman reachability.
            // (Individual app containers are NOT asserted — the pre-Quadlet
            // service restart legitimately takes them down and the boot
            // reconciler can need minutes to bring heavy apps back.)
            let result = match probe_frontend_once().await {
                Ok(()) => match probe_backend_once().await {
                    Ok(()) => probe_container_runtime_once().await,
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            match result {
                Ok(()) => {
                    info!(attempt, "Post-OTA verification succeeded — clearing marker");
                    clear_pending_verification(data_dir).await;
                    return;
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    tracing::warn!(attempt, error = %msg, "Post-OTA probe failed, retrying");
                    last_err = Some(msg);
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    }

    tracing::error!(
        attempts = attempt,
        window_secs = PENDING_VERIFY_WINDOW_SECS,
        last_error = last_err.as_deref().unwrap_or(""),
        new_version = %marker.new_version,
        previous_version = %marker.previous_version,
        "Post-OTA verification FAILED — rolling back"
    );

    // Durable acceptance transfers all work to the outside owner. This process
    // may die immediately: it must not move frontend/backend or clear evidence.
    if let Err(error) = crate::d09_lifecycle::recover("automatic").await {
        tracing::error!(error = %error, "D09 automatic recovery was not accepted");
    }
}

pub async fn load_state(data_dir: &Path) -> Result<UpdateState> {
    let path = data_dir.join(UPDATE_STATE_FILE);
    if !path.exists() {
        let state = UpdateState::default();
        save_state(data_dir, &state).await?;
        return Ok(state);
    }
    let data = fs::read_to_string(&path)
        .await
        .context("Reading update state")?;
    let mut state: UpdateState = serde_json::from_str(&data).context("Parsing update state")?;

    let mut changed = false;

    // Keep current_version in sync with the binary. Sideloaded nodes
    // (ssh + cp /usr/local/bin/archipelago) don't touch the state file,
    // so without this the running 1.7.0-alpha binary would keep seeing
    // `current_version: "1.6.0-alpha"` and re-offer itself as an update.
    let running = env!("CARGO_PKG_VERSION");
    if state.current_version != running {
        state.current_version = running.to_string();
        // Binary version changed (sideload or apply). Any stored
        // `available_update` is either redundant (points at the running
        // version) or stale (points at a version we've already passed —
        // which would surface as a "downgrade" offer in the UI). Clear
        // it unconditionally; the next check_for_updates will repopulate
        // if there's genuinely something newer.
        if !has_staged_update(data_dir).await && !state.update_in_progress {
            state.available_update = None;
            state.manifest_mirror = None;
            state.manifest_signed = false;
            state.manifest_document = None;
        }
        changed = true;
    }

    // `update_in_progress` means a manifest OTA is downloaded and staged,
    // ready for apply. Older git/self-build update paths could leave this
    // flag stuck true without a staging directory, which traps the UI in an
    // unrecoverable state. Heal that on every state load.
    // Missing staging is not proof of a completed D09 disposition. Pending or
    // unknown authority must retain the update flag and its recovery evidence.

    if changed {
        save_state(data_dir, &state).await?;
    }
    Ok(state)
}

/// Marker written only after EVERY component has downloaded and verified.
/// Distinguishes a complete, install-ready staging from the partial files a
/// resumable-but-failed download leaves behind.
const STAGED_COMPLETE_MARKER: &str = ".download-complete";
const STAGED_ATTEMPT_MARKER: &str = ".download-attempt";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct D09StagingGeneration {
    release_identity: String,
    generation: String,
}

impl D09StagingGeneration {
    fn matches(&self, identity: &str, generation: Option<&str>) -> bool {
        self.release_identity == identity && generation == Some(self.generation.as_str())
    }
}

/// Allocate identity before touching component bytes, including failed retries.
/// Retain the previous marker as evidence, but never present it as completion of
/// the replacement download. Callers hold UPDATE_OP_LOCK.
async fn begin_staging_generation(
    staging: &Path,
    manifest: &UpdateManifest,
) -> Result<D09StagingGeneration> {
    let generation = D09StagingGeneration {
        release_identity: d09_release_identity(manifest)?,
        generation: uuid::Uuid::new_v4().simple().to_string(),
    };
    fs::write(
        staging.join(STAGED_ATTEMPT_MARKER),
        serde_json::to_vec(&generation)?,
    )
    .await?;
    match fs::rename(
        staging.join(STAGED_COMPLETE_MARKER),
        staging.join(format!(
            ".download-complete-before-{}",
            generation.generation
        )),
    )
    .await
    {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(generation)
}

async fn completed_staging_generation(staging: &Path) -> Option<D09StagingGeneration> {
    let marker: D09StagingGeneration =
        serde_json::from_slice(&fs::read(staging.join(STAGED_COMPLETE_MARKER)).await.ok()?).ok()?;
    match fs::read(staging.join(STAGED_ATTEMPT_MARKER)).await {
        Ok(raw) => {
            let attempt: D09StagingGeneration = serde_json::from_slice(&raw).ok()?;
            if !attempt.matches(&marker.release_identity, Some(&marker.generation)) {
                return None;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    Some(marker)
}

/// Read-only dashboard projection. Apply still authenticates the selected manifest
/// and verifies every component's bytes under the operation lock.
pub(crate) async fn staged_release_identity(
    data_dir: &Path,
    state: &UpdateState,
) -> Option<String> {
    use sha2::Digest;
    if !state.update_in_progress {
        return None;
    }
    let manifest = state.available_update.as_ref()?;
    let staging = data_dir.join("update-staging");
    let marker = completed_staging_generation(&staging).await?;
    if marker.release_identity != d09_release_identity(manifest).ok()? {
        return None;
    }
    for component in &manifest.components {
        let file = fs::symlink_metadata(staging.join(&component.name))
            .await
            .ok()?;
        if !file.is_file() || file.len() != component.size_bytes {
            return None;
        }
    }
    Some(hex::encode(sha2::Sha256::digest(
        marker.release_identity.as_bytes(),
    )))
}

async fn has_staged_update(data_dir: &Path) -> bool {
    let staging = data_dir.join("update-staging");
    if staging.join(STAGED_ATTEMPT_MARKER).exists() {
        return completed_staging_generation(&staging).await.is_some();
    }
    // Older markers without an attempt record remain readable. New downloads
    // must have matching attempt/completion identities before they are ready.
    fs::metadata(data_dir.join("update-staging").join(STAGED_COMPLETE_MARKER))
        .await
        .is_ok()
}

pub async fn save_state(data_dir: &Path, state: &UpdateState) -> Result<()> {
    let path = data_dir.join(UPDATE_STATE_FILE);
    let data = serde_json::to_string_pretty(state)?;
    fs::write(&path, data).await.context("Writing update state")
}

/// Preserve the original signed document, before mirror URL rewriting. This
/// cache is untrusted input: application admission must verify it again and
/// bind its component identity to the selected and staged update.
async fn cache_signed_manifest(data_dir: &Path, raw: &serde_json::Value) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let temporary = data_dir.join(format!(".update-manifest-{}", uuid::Uuid::new_v4()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .await?;
    file.write_all(&serde_json::to_vec(raw)?).await?;
    file.sync_all().await?;
    drop(file);
    fs::rename(&temporary, data_dir.join(SIGNED_MANIFEST_FILE)).await?;
    Ok(())
}

/// Check for available updates by walking the mirror list. The first
/// mirror that returns a parseable manifest with a strictly-newer
/// version wins; if no mirror offers a newer version, the node is
/// reported as up-to-date. Per-mirror we retry up to 3 times on
/// transient failures.
///
/// Manifest `download_url`s are origin-rewritten to match the mirror
/// we fetched from, so switching mirrors in the UI also switches where
/// component downloads come from — even if the publisher baked an
/// absolute URL pointing at a different server into the manifest.
pub async fn check_for_updates(data_dir: &Path) -> Result<UpdateState> {
    // Serialize the entire read/check/save with completion projection. A slow
    // check must never save an old update_in_progress flag after reconciliation.
    let _op = UPDATE_OP_LOCK.lock().await;
    check_for_updates_locked(data_dir).await
}

async fn check_for_updates_locked(data_dir: &Path) -> Result<UpdateState> {
    let mut state = load_state(data_dir).await?;

    info!("Checking for updates...");
    let client = reqwest::Client::builder()
        // Short per-attempt HTTP timeout so a wedged mirror doesn't
        // delay the whole check — we'd rather move on to the next
        // mirror quickly than sit waiting on a slow one. 15s covers
        // slow but alive mirrors.
        .timeout(std::time::Duration::from_secs(15))
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .context("Failed to create HTTP client")?;

    // Env override (ARCHIPELAGO_UPDATE_URL) short-circuits the mirror
    // list — used on dev boxes that point at a local gitea. Otherwise
    // walk the operator-configured list and fall through on failure.
    let mirrors: Vec<String> = if std::env::var("ARCHIPELAGO_UPDATE_URL").is_ok() {
        vec![update_manifest_url()]
    } else {
        load_mirrors(data_dir)
            .await
            .unwrap_or_else(|_| default_mirrors())
            .into_iter()
            .map(|m| m.url)
            .collect()
    };

    let mut last_err: Option<String> = None;
    let mut handled = false;
    'mirrors: for manifest_url in mirrors.iter() {
        for attempt in 1..=3u8 {
            if attempt > 1 {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            match client.get(manifest_url).send().await {
                Ok(resp) if resp.status().is_success() => match resp
                    .json::<serde_json::Value>()
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|raw| {
                        parse_and_verify_manifest(raw.clone())
                            .map(|(manifest, signed)| (manifest, signed, raw))
                    }) {
                    Ok((mut manifest, signed, raw)) => {
                        rewrite_manifest_origins(&mut manifest, manifest_url);
                        if is_newer(&manifest.version, &state.current_version) {
                            info!(
                                current = %state.current_version,
                                available = %manifest.version,
                                mirror = %manifest_url,
                                signed,
                                "Update available"
                            );
                            cache_signed_manifest(data_dir, &raw).await?;
                            state.available_update = Some(manifest);
                            state.manifest_mirror = Some(manifest_url.clone());
                            state.manifest_signed = signed;
                            state.manifest_document = Some(raw);
                        } else {
                            // Manifest version matches us or is behind
                            // us — either we're current, or this mirror
                            // is stale. Try the next mirror; if all are
                            // stale or at our version we'll fall through
                            // to "up to date".
                            debug!(
                                current = %state.current_version,
                                manifest = %manifest.version,
                                mirror = %manifest_url,
                                "No newer version in manifest"
                            );
                            state.manifest_mirror = None;
                            state.available_update = None;
                            state.manifest_signed = false;
                            state.manifest_document = None;
                            handled = true;
                            continue 'mirrors;
                        }
                        handled = true;
                        break 'mirrors;
                    }
                    Err(e) => last_err = Some(format!("{}: parse: {}", manifest_url, e)),
                },
                Ok(resp) => {
                    last_err = Some(format!("{}: HTTP {}", manifest_url, resp.status()));
                }
                Err(e) => {
                    last_err = Some(format!("{}: {}", manifest_url, e));
                }
            }
        }
        tracing::debug!(mirror = %manifest_url, "Mirror exhausted, trying next");
    }
    if !handled {
        if let Some(e) = last_err {
            debug!("Update check failed across all mirrors: {}", e);
        }
    }

    state.last_check = Some(chrono::Utc::now().to_rfc3339());
    save_state(data_dir, &state).await?;
    Ok(state)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorTestResult {
    pub reachable: bool,
    pub latency_ms: u64,
    pub http_status: Option<u16>,
    pub error: Option<String>,
}

/// Ping a mirror's manifest URL and return reachability + wall-clock
/// latency. Used by the "Test mirror" button so operators can sanity-
/// check a newly added mirror without running a full update check.
pub async fn test_mirror(url: &str) -> MirrorTestResult {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .connect_timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return MirrorTestResult {
                reachable: false,
                latency_ms: 0,
                http_status: None,
                error: Some(format!("client build failed: {}", e)),
            }
        }
    };
    let start = std::time::Instant::now();
    match client.get(url).send().await {
        Ok(resp) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            let status = resp.status();
            if status.is_success() {
                MirrorTestResult {
                    reachable: true,
                    latency_ms,
                    http_status: Some(status.as_u16()),
                    error: None,
                }
            } else {
                MirrorTestResult {
                    reachable: false,
                    latency_ms,
                    http_status: Some(status.as_u16()),
                    error: Some(format!("HTTP {}", status.as_u16())),
                }
            }
        }
        Err(e) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            MirrorTestResult {
                reachable: false,
                latency_ms,
                http_status: None,
                error: Some(e.to_string()),
            }
        }
    }
}

/// Get current update status without checking remote.
pub async fn get_status(data_dir: &Path) -> Result<UpdateState> {
    if public_admission::selected_runtime_mode()? == public_admission::RuntimeMode::Legacy {
        return public_admission::status(data_dir).await;
    }
    // Do not hold the download/apply lock while waiting on the owner. Exact
    // staging-generation comparison below rejects a download completed meanwhile.
    let disposition = crate::d09_lifecycle::inspect().await;
    status_from_d09_disposition(data_dir, disposition).await
}

async fn status_from_d09_disposition(
    data_dir: &Path,
    disposition: Result<crate::d09_lifecycle::Status>,
) -> Result<UpdateState> {
    let Ok(_op) = UPDATE_OP_LOCK.try_lock() else {
        // Polling an active download/check is read-only: load_state's version
        // repair must not race a serialized state write with an old snapshot.
        return match fs::read(data_dir.join(UPDATE_STATE_FILE)).await {
            Ok(raw) => Ok(serde_json::from_slice(&raw)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UpdateState::default()),
            Err(e) => Err(e.into()),
        };
    };
    let mut state = load_state(data_dir).await?;
    if let Ok(status) = disposition {
        reconcile_d09_completion(data_dir, &mut state, &status).await?;
    }
    Ok(state)
}

async fn reconcile_d09_completion(
    data_dir: &Path,
    state: &mut UpdateState,
    status: &crate::d09_lifecycle::Status,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    if !status.recovery_complete() {
        return Ok(());
    }
    // A later manual restore can complete after the APPLY staging was already
    // reconciled. Rollback availability describes the authenticated running
    // disposition, independently of whether a newer download is staged.
    let rollback_available = status.config_action == "APPLY";
    if state.rollback_available != rollback_available {
        state.rollback_available = rollback_available;
        save_state(data_dir, state).await?;
    }
    let staging = data_dir.join("update-staging");
    // The caller holds UPDATE_OP_LOCK. Retain evidence rather than delete it;
    // a successor download cannot be mistaken for this completed generation.
    let retained = data_dir.join(format!(
        "update-completed-{}-{}",
        status.transaction_id.as_deref().unwrap_or("unknown"),
        status.staging_generation.as_deref().unwrap_or("unknown")
    ));
    // The persisted staging identity survives checks/dismissals of the remote
    // offer. A C offer is not evidence that C has actually been downloaded.
    let source = if staging.exists() {
        &staging
    } else {
        &retained
    };
    let Some(marker) = completed_staging_generation(source).await else {
        return Ok(());
    };
    if status.staging_generation.as_deref() != Some(marker.generation.as_str())
        || hex::encode(Sha256::digest(marker.release_identity.as_bytes()))
            != status.selected_release_digest
    {
        return Ok(());
    }
    if staging.exists() {
        anyhow::ensure!(
            !retained.exists(),
            "completed staging evidence already exists"
        );
        fs::rename(&staging, &retained).await?;
    }
    state.update_in_progress = false;
    state.rollback_available = status.config_action == "APPLY";
    if state.available_update.as_ref().is_none_or(|offer| {
        d09_release_identity(offer).ok().as_deref() == Some(marker.release_identity.as_str())
    }) {
        state.available_update = None;
        state.manifest_mirror = None;
        state.manifest_signed = false;
        state.manifest_document = None;
    }
    save_state(data_dir, state).await
}

/// Dismiss the available update notification.
pub async fn dismiss_update(data_dir: &Path) -> Result<()> {
    let _op = UPDATE_OP_LOCK.lock().await;
    let mut state = load_state(data_dir).await?;
    state.available_update = None;
    save_state(data_dir, &state).await
}

/// Download update components to a staging directory.
/// Verifies SHA256 hash for each component.
///
/// Robustness: each component download is **resumable** via HTTP Range
/// requests and retried up to 6 times with exponential backoff. When
/// gitea drops the connection mid-stream (happens regularly at slow
/// raw-file throughput), the next attempt picks up where the previous
/// one left off instead of restarting from byte zero. SHA256 is
/// verified over the complete file at the end of each component, so a
/// partially-corrupt resume still fails cleanly.
pub async fn download_update(data_dir: &Path) -> Result<DownloadProgress> {
    let _op = UPDATE_OP_LOCK.try_lock().map_err(|_| {
        anyhow::anyhow!("Update already in progress — another download or apply is already running")
    })?;
    let mut state = load_state(data_dir).await?;
    if state.available_update.is_none() {
        state = check_for_updates_locked(data_dir).await?;
    }
    // This must precede staging writes and all component network requests.
    let authenticated = authenticated_state_manifest(&state)?;
    let manifest = &authenticated;

    // Reserve space before writing staging or requesting component bytes. The
    // fixed owner can inspect protected recovery storage and retire only
    // verified successful history while preserving the current rollback pair.
    if data_dir == Path::new("/var/lib/archipelago")
        && public_admission::selected_runtime_mode()? == public_admission::RuntimeMode::Legacy
    {
        let bytes = manifest
            .components
            .iter()
            .try_fold(0u64, |total, component| {
                total
                    .checked_add(component.size_bytes)
                    .context("Update size overflow")
            })?;
        let reserved = bytes
            .checked_mul(3)
            .context("Update reservation overflow")?
            .to_string();
        let budget = host_sudo_output_with_input(
            &[
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "check-retention-budget",
                &reserved,
            ],
            b"",
        )
        .await?;
        anyhow::ensure!(
            budget.status.success(),
            "Update storage check refused; recovery copies were preserved. {}",
            String::from_utf8_lossy(&budget.stderr).trim()
        );
        let reply: serde_json::Value = serde_json::from_slice(&budget.stdout)?;
        anyhow::ensure!(
            reply == serde_json::json!({"admitted": true}),
            "Invalid update storage check response"
        );
    }

    let staging_dir = data_dir.join("update-staging");
    // A root-run bootstrap can leave its completed pair private to root.
    // Only the fixed owner can match and retain that pair. Do not widen its
    // permissions, erase its evidence, or use this route on protected nodes.
    #[cfg(unix)]
    if data_dir == Path::new("/var/lib/archipelago") {
        use std::os::unix::fs::MetadataExt;
        if let Ok(metadata) = fs::symlink_metadata(&staging_dir).await {
            if metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o077 == 0 {
                anyhow::ensure!(
                    public_admission::selected_runtime_mode()?
                        == public_admission::RuntimeMode::Legacy,
                    "protected updater cannot retire legacy bootstrap staging"
                );
                let retired = host_sudo_output_with_input(
                    &[
                        "/usr/local/bin/archipelago",
                        "public-update-owner-v1",
                        "retire-completed-staging",
                    ],
                    b"",
                )
                .await?;
                anyhow::ensure!(
                    retired.status.success(),
                    "bootstrap staging retirement refused; evidence retained"
                );
                let reply: serde_json::Value = serde_json::from_slice(&retired.stdout)?;
                anyhow::ensure!(
                    reply == serde_json::json!({"retained": true}),
                    "invalid staging retirement response"
                );
            }
        }
    }
    fs::create_dir_all(&staging_dir)
        .await
        .context("Failed to create staging dir")?;
    let generation = begin_staging_generation(&staging_dir, manifest).await?;

    let client = reqwest::Client::builder()
        // Per-request budget; each attempt gets the full window, and a retry
        // resumes via Range from the partial file (download_component_resumable),
        // so this is an upper bound per attempt, not the whole download. Sized
        // generously for slow machines on slow links: a ~200MB release at a
        // crawling ~50KB/s is ~70min, which the old 1h budget could cut off
        // mid-attempt. 3h leaves ample headroom; raising it cannot slow down or
        // break a fast download (those finish well inside the old limit).
        .timeout(std::time::Duration::from_secs(10800))
        .connect_timeout(std::time::Duration::from_secs(60))
        .build()
        .context("Failed to create HTTP client")?;

    let mut downloaded = 0u64;
    let total_bytes: u64 = manifest.components.iter().map(|c| c.size_bytes).sum();

    info!(
        version = %manifest.version,
        components = manifest.components.len(),
        total_bytes,
        staging = %staging_dir.display(),
        "Starting update download"
    );

    // Clear any stale cancel flag from a prior aborted run, then seed
    // the live counters so polls during the handshake show the right
    // denominator immediately instead of 0/0 → NaN%.
    DOWNLOAD_CANCEL.store(false, Ordering::Relaxed);
    DOWNLOAD_TOTAL.store(total_bytes, Ordering::Relaxed);
    DOWNLOAD_BYTES.store(0, Ordering::Relaxed);
    DOWNLOAD_PROGRESS_AT.store(now_ms(), Ordering::Relaxed);

    // Consult swarm peers only when the node has opted into DHT mode. In Origin
    // mode (default) this stays empty so every component goes straight to the
    // HTTP origin — instant, no-rebuild fallback while live-testing the swarm.
    let update_source = load_update_source(data_dir).await;
    let provide_dht = load_provide_dht(data_dir).await;
    let swarm_providers = if update_source == UpdateSource::Swarm {
        crate::swarm::providers()
    } else {
        Vec::new()
    };
    if update_source == UpdateSource::Swarm {
        info!(
            providers = swarm_providers.len(),
            "Update source = DHT swarm (origin still wins as fallback)"
        );
    }

    for component in &manifest.components {
        if is_canceled() {
            DOWNLOAD_TOTAL.store(0, Ordering::Relaxed);
            DOWNLOAD_BYTES.store(0, Ordering::Relaxed);
            anyhow::bail!("Download canceled");
        }
        info!(name = %component.name, url = %component.download_url, "Downloading component");
        let dest = staging_dir.join(&component.name);

        // DHT Phase 2: when the manifest pins a BLAKE3 digest, route the fetch
        // through the swarm seam (swarm-assist, origin always wins). With no
        // providers registered (iroh-swarm feature off) this is identical to
        // calling the resumable HTTP origin directly — same bytes, now
        // content-addressed. A swarm hit is BLAKE3-verified inside the seam;
        // we still enforce the mandatory SHA-256 gate on peer bytes here and
        // re-fetch from origin if a (consistency-broken) peer slips through.
        let digest = component.blake3.as_deref().and_then(|b| {
            let s = b.trim();
            let normalized = if s.contains(':') {
                s.to_string()
            } else {
                format!("blake3:{s}")
            };
            crate::content_hash::ContentDigest::parse(&normalized).ok()
        });
        if let Some(digest) = digest {
            let client_ref = &client;
            let dest_ref = &dest;
            let source = crate::swarm::fetch_content_addressed(
                &digest,
                &swarm_providers,
                &dest,
                move || async move {
                    download_component_resumable(client_ref, component, dest_ref, downloaded).await
                },
            )
            .await?;
            if source == crate::swarm::FetchSource::Swarm {
                let bytes = tokio::fs::read(&dest).await?;
                if crate::content_hash::sha256_hex(&bytes) != component.sha256 {
                    warn!(
                        name = %component.name,
                        "swarm bytes passed BLAKE3 but failed the SHA-256 manifest gate — re-fetching from origin"
                    );
                    let _ = tokio::fs::remove_file(&dest).await;
                    download_component_resumable(&client, component, &dest, downloaded).await?;
                }
            }
            // This is a PUBLIC release blob and it just passed both the BLAKE3 and
            // SHA-256 gates — announce that we can now seed it to peers. Gated on
            // the node's "provide to swarm" preference (default on); best-effort,
            // inert unless the iroh swarm is active, and never blocks the install.
            // Independent of fetch source: an origin-fetching node can still seed.
            if provide_dht {
                crate::swarm::announce_held_blob(&digest.hex, &dest).await;
            }
        } else {
            download_component_resumable(&client, component, &dest, downloaded).await?;
        }
        downloaded += component.size_bytes;
        DOWNLOAD_BYTES.store(downloaded, Ordering::Relaxed);
        info!(
            name = %component.name,
            bytes = component.size_bytes,
            "Component downloaded and verified"
        );
    }

    // Publish completion only after verification, using the identity allocated
    // before component writes. A failed replacement never inherits completion.
    fs::write(
        staging_dir.join(STAGED_COMPLETE_MARKER),
        serde_json::to_vec(&generation)?,
    )
    .await?;
    let mut state = load_state(data_dir).await?;
    state.update_in_progress = true;
    save_state(data_dir, &state).await?;

    Ok(DownloadProgress {
        total_bytes,
        downloaded_bytes: downloaded,
        components_downloaded: manifest.components.len(),
        staging_dir: staging_dir.to_string_lossy().to_string(),
    })
}

/// Download a single component to `dest`, resuming from the end of
/// any existing partial file via a Range request. Retries up to 6
/// times with exponential backoff (5s, 15s, 30s, 60s, 120s, 180s).
/// Verifies the SHA256 over the full file at the end.
async fn download_component_resumable(
    client: &reqwest::Client,
    component: &ComponentUpdate,
    dest: &Path,
    prior_total: u64,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    const MAX_ATTEMPTS: u32 = 6;
    const BACKOFFS: [u64; 5] = [5, 15, 30, 60, 120];

    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 1..=MAX_ATTEMPTS {
        let existing_len = match tokio::fs::metadata(dest).await {
            Ok(m) => m.len(),
            Err(_) => 0,
        };
        if existing_len >= component.size_bytes {
            // File is already complete (a resumed run finished it, or a
            // leftover from an earlier attempt) — verify it instead of
            // trusting it. The old code `break`d here, which skipped
            // verification entirely AND landed on the error return below
            // ("download failed without a captured error").
            match verify_component_on_disk(component, dest).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    let _ = tokio::fs::remove_file(dest).await;
                    last_err = Some(e);
                    continue;
                }
            }
        }
        if attempt > 1 {
            let delay = BACKOFFS[(attempt as usize - 2).min(BACKOFFS.len() - 1)];
            tracing::warn!(
                name = %component.name,
                attempt,
                resume_at = existing_len,
                "Retrying download in {}s (previous error: {})",
                delay,
                last_err.as_ref().map(|e| e.to_string()).unwrap_or_default()
            );
            // Sleep in 500ms slices so a Cancel during backoff wakes
            // promptly instead of waiting out the full exponential window.
            let slices = delay * 2;
            for _ in 0..slices {
                if is_canceled() {
                    anyhow::bail!("Download canceled");
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
        if is_canceled() {
            anyhow::bail!("Download canceled");
        }

        let mut req = client.get(&component.download_url);
        if existing_len > 0 {
            req = req.header("Range", format!("bytes={}-", existing_len));
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(anyhow::anyhow!(e));
                continue;
            }
        };
        let status = resp.status();
        // 200 OK on a fresh start, 206 Partial Content on a resume
        // that the server honoured. Anything else is a problem.
        let is_resume = existing_len > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT;
        let is_fresh = existing_len == 0 && status.is_success();
        let server_ignored_range = existing_len > 0 && status == reqwest::StatusCode::OK;
        if !is_resume && !is_fresh && !server_ignored_range {
            last_err = Some(anyhow::anyhow!(
                "HTTP {} for {} (resume offset {})",
                status,
                component.name,
                existing_len
            ));
            continue;
        }
        // If the server ignored Range (returned 200 with the full
        // body), wipe the partial file and start over.
        let mut file = if server_ignored_range {
            let _ = tokio::fs::remove_file(dest).await;
            tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(dest)
                .await
                .context("open staging file")?
        } else if is_resume {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(dest)
                .await
                .context("open staging file for append")?
        } else {
            tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(dest)
                .await
                .context("open staging file")?
        };

        let mut resp = resp;
        let mut stream_err = false;
        let mut on_disk = existing_len;
        let mut canceled = false;
        loop {
            if is_canceled() {
                canceled = true;
                break;
            }
            match resp.chunk().await {
                Ok(Some(bytes)) => {
                    if let Err(e) = file.write_all(&bytes).await {
                        last_err = Some(anyhow::anyhow!(e).context("writing chunk"));
                        stream_err = true;
                        break;
                    }
                    on_disk += bytes.len() as u64;
                    DOWNLOAD_BYTES.store(
                        prior_total + on_disk.min(component.size_bytes),
                        Ordering::Relaxed,
                    );
                    DOWNLOAD_PROGRESS_AT.store(now_ms(), Ordering::Relaxed);
                }
                Ok(None) => break, // stream ended cleanly
                Err(e) => {
                    last_err = Some(anyhow::anyhow!(e).context("reading chunk"));
                    stream_err = true;
                    break;
                }
            }
        }
        if canceled {
            // Best-effort: the partial file is re-validated (size + sha)
            // when the download resumes, so a lost tail here is harmless.
            let _ = file.flush().await;
            drop(file);
            DOWNLOAD_TOTAL.store(0, Ordering::Relaxed);
            DOWNLOAD_BYTES.store(0, Ordering::Relaxed);
            anyhow::bail!("Download canceled");
        }
        // A failed flush/sync surfaces later as a size/sha mismatch and a
        // resume, but log it — this is where ENOSPC first shows itself.
        if let Err(e) = file.flush().await {
            warn!("Staging file flush failed: {e:#}");
        }
        if let Err(e) = file.sync_all().await {
            warn!("Staging file sync failed: {e:#}");
        }
        drop(file);
        if stream_err {
            continue;
        }

        // Stream ended cleanly. If we've got the expected size, verify
        // the SHA and succeed. Otherwise loop to resume from the new
        // offset on the next attempt.
        let final_len = tokio::fs::metadata(dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if final_len < component.size_bytes {
            last_err = Some(anyhow::anyhow!(
                "download truncated: got {} of {} bytes",
                final_len,
                component.size_bytes
            ));
            continue;
        }

        // Full file — verify hashes. On mismatch the file on disk is
        // garbage: nuke it and start over from scratch on the next attempt.
        match verify_component_on_disk(component, dest).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                let _ = tokio::fs::remove_file(dest).await;
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("download failed without a captured error")))
}

/// Verify a fully-downloaded component file on disk: SHA-256 is the
/// mandatory gate; when the manifest also pins a BLAKE3 digest it must
/// match too (BLAKE3 is the hash the iroh swarm fetches/verifies by, so
/// a present-but-wrong BLAKE3 means the bytes aren't swarm-consistent —
/// treated exactly like a SHA mismatch). Err = mismatch; the caller
/// decides whether to remove the file and retry.
async fn verify_component_on_disk(component: &ComponentUpdate, dest: &Path) -> Result<()> {
    use sha2::{Digest, Sha256};
    let bytes = tokio::fs::read(dest)
        .await
        .context("read staging file for hash check")?;
    let hash = hex::encode(Sha256::digest(&bytes));
    if hash != component.sha256 {
        anyhow::bail!(
            "SHA256 mismatch for {}: expected {}, got {}",
            component.name,
            component.sha256,
            hash
        );
    }
    if let Some(b3) = component.blake3.as_deref() {
        let expected = b3.trim().strip_prefix("blake3:").unwrap_or(b3.trim());
        let actual = crate::content_hash::blake3_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            anyhow::bail!(
                "BLAKE3 mismatch for {}: expected {}, got {}",
                component.name,
                expected,
                actual
            );
        }
    }
    Ok(())
}

/// Re-verify every manifest component against the bytes actually sitting
/// in staging, immediately before install. The download path verifies as
/// it goes, but staging can change between download and apply — on .198
/// (v1.7.103, 2026-07-18) a concurrent download was re-filling a wiped
/// staging dir when apply ran, and a 17MB partial of the 49MB binary got
/// installed. This apply-time gate is the one that must never be skipped.
async fn verify_staged_components(staging_dir: &Path, manifest: &UpdateManifest) -> Result<()> {
    for component in &manifest.components {
        let dest = staging_dir.join(&component.name);
        let len = tokio::fs::metadata(&dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if len != component.size_bytes {
            anyhow::bail!(
                "Update staging is inconsistent: component {} is {} bytes but the manifest says {} — \
                 re-download before applying (incomplete or concurrently-rewritten download)",
                component.name,
                len,
                component.size_bytes
            );
        }
        verify_component_on_disk(component, &dest)
            .await
            .with_context(|| {
                format!(
                    "staged component {} failed verification — refusing to apply",
                    component.name
                )
            })?;
        if component.name == "archipelago" {
            architecture::validate_backend(&dest)?;
        }
    }
    Ok(())
}

/// Cancel an in-flight download. Sets the cancellation flag so the
/// download loop bails out at the next chunk or backoff boundary, then
/// zeros the live counters and wipes the staging directory so the UI
/// sees "no active download" immediately and the next attempt starts
/// clean. Safe to call even when no download is running.
pub async fn cancel_download(data_dir: &Path) -> Result<()> {
    DOWNLOAD_CANCEL.store(true, Ordering::Relaxed);
    DOWNLOAD_BYTES.store(0, Ordering::Relaxed);
    DOWNLOAD_TOTAL.store(0, Ordering::Relaxed);
    // Only wipe staging when no download/apply holds the op lock. Wiping
    // under a live operation is how .198 ended up applying a re-filling
    // staging dir; with the lock held elsewhere we just set the cancel
    // flag and let the in-flight loop bail at its next chunk boundary
    // (partials are size+hash revalidated on the next resume anyway).
    let staging = data_dir.join("update-staging");
    let wiped = match UPDATE_OP_LOCK.try_lock() {
        Ok(_op) => {
            if staging.exists() {
                tokio::fs::remove_dir_all(&staging).await.is_ok()
            } else {
                false
            }
        }
        Err(_) => false,
    };
    // Clear the "downloaded, ready to apply" marker too — a canceled
    // download is not a staged update.
    let mut cleared_marker = false;
    if let Ok(mut state) = load_state(data_dir).await {
        if state.update_in_progress {
            state.update_in_progress = false;
            if let Err(e) = save_state(data_dir, &state).await {
                warn!("Failed to persist cleared update_in_progress: {e:#}");
            }
            cleared_marker = true;
        }
    }
    info!(
        staging = %staging.display(),
        wiped,
        cleared_marker,
        "Update download canceled"
    );
    Ok(())
}

/// Run a command as root, but *outside* the archipelago service's
/// restricted mount namespace.
///
/// archipelago.service uses `ProtectSystem=strict`, which makes `/opt`
/// and `/usr` read-only inside the service — and sudo inherits the
/// namespace, so `sudo mv /opt/archipelago/...` fails with EROFS even
/// though sudo itself is root. `systemd-run --wait` spawns a transient
/// service unit that inherits systemd's default protections (i.e. none
/// of ours), escaping the namespace.
pub(crate) async fn host_sudo(args: &[&str]) -> Result<std::process::ExitStatus> {
    anyhow::ensure!(
        !crate::host_access::installed(),
        "protected manager requires a typed host operation"
    );
    #[cfg(test)]
    {
        anyhow::ensure!(
            std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
            "Host-operation tests require scripts/test-backend-isolated.sh"
        );
        let (program, args) = args.split_first().context("Missing test command")?;
        // Run inside the test namespace, never escape through sudo/systemd-run.
        return tokio::process::Command::new(program)
            .args(args)
            .status()
            .await
            .context("isolated test command failed");
    }

    #[cfg(not(test))]
    {
        let mut full: Vec<&str> = vec![
            "systemd-run",
            "--wait",
            "--quiet",
            "--collect",
            "--pipe",
            // Shell snippets passed as one argument must reach the child intact.
            // systemd-run otherwise expands $VAR/${VAR} against the manager's
            // environment before `sh -lc` can see them (and usually replaces them
            // with empty strings).
            "--expand-environment=no",
            "--",
        ];
        full.extend_from_slice(args);
        tokio::process::Command::new("sudo")
            .args(&full)
            .status()
            .await
            .context("sudo systemd-run spawn failed")
    }
}

/// Privileged command with data on stdin, never interpolated into argv/shell.
/// Tests retain the same mandatory namespace boundary as host_sudo.
pub(crate) async fn host_sudo_with_input(
    args: &[&str],
    input: &[u8],
) -> Result<std::process::ExitStatus> {
    use std::process::Stdio;
    anyhow::ensure!(
        !crate::host_access::installed(),
        "protected manager requires a typed host operation"
    );
    use tokio::io::AsyncWriteExt;
    #[cfg(test)]
    let mut command = {
        anyhow::ensure!(
            std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
            "Host-operation tests require scripts/test-backend-isolated.sh"
        );
        let (program, args) = args.split_first().context("Missing test command")?;
        let mut command = tokio::process::Command::new(program);
        command.args(args);
        command
    };
    #[cfg(not(test))]
    let mut command = {
        let mut command = tokio::process::Command::new("sudo");
        command
            .args([
                "systemd-run",
                "--wait",
                "--quiet",
                "--collect",
                "--pipe",
                "--expand-environment=no",
                "--",
            ])
            .args(args);
        command
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("privileged stdin command failed")?;
    let mut stdin = child.stdin.take().context("Missing command stdin")?;
    let written = stdin.write_all(input).await;
    drop(stdin);
    let status = child
        .wait()
        .await
        .context("privileged stdin command wait failed")?;
    written.context("privileged command input failed")?;
    Ok(status)
}

/// Same mechanism as `host_sudo` but captures stdout — for read-only probes
/// (e.g. `stat`) where the answer is in the output, not the exit status.
pub(crate) async fn host_sudo_output(args: &[&str]) -> Result<std::process::Output> {
    anyhow::ensure!(
        !crate::host_access::installed(),
        "protected manager requires a typed host operation"
    );
    #[cfg(test)]
    {
        anyhow::ensure!(
            std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
            "Host-operation tests require scripts/test-backend-isolated.sh"
        );
        let (program, args) = args.split_first().context("Missing test command")?;
        // Run inside the test namespace, never escape through sudo/systemd-run.
        return tokio::process::Command::new(program)
            .args(args)
            .output()
            .await
            .context("isolated test command failed");
    }

    #[cfg(not(test))]
    {
        let mut full: Vec<&str> = vec![
            "systemd-run",
            "--wait",
            "--quiet",
            "--collect",
            "--pipe",
            "--expand-environment=no",
            "--",
        ];
        full.extend_from_slice(args);
        tokio::process::Command::new("sudo")
            .args(&full)
            .output()
            .await
            .context("sudo systemd-run output spawn failed")
    }
}

fn valid_public_owner_arguments(args: &[&str]) -> bool {
    matches!(args, [mode] if matches!(*mode,
        "status" | "request-recovery" | "adopt" | "retire-completed-staging" | "maintain-retention"))
        || matches!(args, ["check-retention-budget", bytes]
            if !bytes.is_empty() && bytes.len() <= 20 && bytes.bytes().all(|b| b.is_ascii_digit()))
        || matches!(args, ["submit", identity]
            if identity.len() == 64 && identity.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

// Only the installed finite CLI is available through the service sudo policy.
// Root CLI code, not a daemon-selected command, chooses its host worker.
fn public_owner_sudo_command(args: &[&str]) -> Result<tokio::process::Command> {
    ensure!(
        match args {
            ["/usr/local/bin/archipelago", "public-update-prepare-v1"] => true,
            ["/usr/local/bin/archipelago", "public-update-owner-v1", owner_args @ ..] =>
                valid_public_owner_arguments(owner_args),
            _ => false,
        },
        "invalid typed public owner command"
    );
    let mut command = tokio::process::Command::new("/usr/bin/sudo");
    command.args(["-n", "--"]).args(args);
    Ok(command)
}

async fn host_sudo_output_with_input(args: &[&str], input: &[u8]) -> Result<std::process::Output> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    anyhow::ensure!(
        !crate::host_access::installed(),
        "protected manager requires a typed host operation"
    );
    anyhow::ensure!(input.len() <= 65536, "oversized preparation request");
    #[cfg(test)]
    let mut command = {
        anyhow::ensure!(
            std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
            "Host-operation tests require scripts/test-backend-isolated.sh"
        );
        let (program, arguments) = args.split_first().context("missing isolated command")?;
        let mut command = tokio::process::Command::new(program);
        command.args(arguments);
        command
    };
    #[cfg(not(test))]
    let mut command = { public_owner_sudo_command(args)? };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().context("missing preparation stdin")?;
    let written = stdin.write_all(input).await;
    drop(stdin);
    let output = child.wait_with_output().await?;
    written?;
    anyhow::ensure!(
        output.stdout.len() <= 65536 && output.stderr.len() <= 65536,
        "oversized preparation response"
    );
    Ok(output)
}

/// Apply a downloaded update. Backs up current binaries, replaces with staged versions.
pub async fn apply_update(data_dir: &Path) -> Result<()> {
    apply_selected_update(data_dir, None).await.map(|_| ())
}

fn lower_hex(s: &str, length: usize) -> bool {
    s.len() == length
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn public_release_identity(manifest: &UpdateManifest) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(hex::encode(Sha256::digest(
        d09_release_identity(manifest)?.as_bytes(),
    )))
}

type ApplyResult = std::result::Result<&'static str, String>;
type ApplyReceiver = tokio::sync::watch::Receiver<Option<ApplyResult>>;
static PUBLIC_APPLY: std::sync::Mutex<Option<(String, ApplyReceiver)>> =
    std::sync::Mutex::new(None);

pub(crate) async fn apply_selected_update(
    data_dir: &Path,
    requested: Option<&str>,
) -> Result<&'static str> {
    if let Some(identity) = requested {
        ensure!(
            lower_hex(identity, 64),
            "Update release identity is invalid"
        );
    }
    if data_dir != Path::new("/var/lib/archipelago")
        || public_admission::selected_runtime_mode()? != public_admission::RuntimeMode::Legacy
    {
        return apply_update_once(data_dir, requested).await;
    }
    // The key coalesces calls. Only apply_update_once, under UPDATE_OP_LOCK,
    // can authenticate the selected manifest and authorize mutation.
    let identity = match requested {
        Some(id) => id.to_owned(),
        None => {
            let Some(marker) = completed_staging_generation(&data_dir.join("update-staging")).await
            else {
                // Older downloads used a plain completion marker. Keep their
                // original full staged-data admission and diagnostics.
                return apply_update_once(data_dir, None).await;
            };
            let state: UpdateState =
                serde_json::from_slice(&fs::read(data_dir.join(UPDATE_STATE_FILE)).await?)?;
            let selected = authenticated_state_manifest(&state)?;
            ensure!(
                d09_release_identity(&selected)? == marker.release_identity,
                "Update staging differs from the selected release"
            );
            public_release_identity(&selected)?
        }
    };
    let data = data_dir.to_owned();
    join_public_apply(&PUBLIC_APPLY, identity.clone(), async move {
        if public_admission::accepted_release(
            &public_admission::read_owner_status().await?,
            &identity,
        )? {
            return Ok("public");
        }
        apply_update_once(&data, Some(&identity)).await
    })
    .await
}

async fn join_public_apply(
    slot: &std::sync::Mutex<Option<(String, ApplyReceiver)>>,
    identity: String,
    operation: impl std::future::Future<Output = Result<&'static str>> + Send + 'static,
) -> Result<&'static str> {
    let mut receiver = {
        let mut active = slot
            .lock()
            .map_err(|_| anyhow::anyhow!("Update operation state unavailable"))?;
        if let Some((key, receiver)) = active
            .as_ref()
            .filter(|(_, r)| r.borrow().is_none() && r.has_changed().is_ok())
        {
            ensure!(
                key == &identity,
                "A different update release is already being applied"
            );
            receiver.clone()
        } else {
            let (tx, rx) = tokio::sync::watch::channel(None);
            *active = Some((identity, rx.clone()));
            // The first browser can disconnect while the root worker is copying.
            tokio::spawn(async move {
                tx.send_replace(Some(operation.await.map_err(|e| e.to_string())));
            });
            rx
        }
    };
    let result = receiver
        .wait_for(Option::is_some)
        .await
        .context("Update operation ended without acknowledgement")?;
    result
        .as_ref()
        .expect("waited for result")
        .clone()
        .map_err(anyhow::Error::msg)
}

async fn apply_update_once(data_dir: &Path, requested: Option<&str>) -> Result<&'static str> {
    let _op = UPDATE_OP_LOCK.try_lock().map_err(|_| {
        anyhow::anyhow!("Update already in progress — another download or apply is already running")
    })?;
    // Read-only admission comes before invoking the privileged owner. It is not
    // installation authority: D09 must still acquire and validate its protected
    // transaction before any mutation, including revalidating its exact bytes.
    let manifest = validate_staged_update(data_dir).await?;
    if let Some(expected) = requested {
        ensure!(
            public_release_identity(&manifest)? == expected,
            "Update download differs from the selected release"
        );
    }
    if public_admission::selected_runtime_mode()? == public_admission::RuntimeMode::Legacy {
        let prepared = public_admission::prepare(data_dir, &manifest).await?;
        return public_admission::activate(&prepared)
            .await
            .map(|_| "public");
    }
    let selected = d09_release_identity(&manifest)?;
    if let Some(required) = &manifest.os_update {
        let owner = crate::d09_lifecycle::inspect().await
            .context("OS updater status unavailable; ask the administrator to check the protected updater before applying")?;
        owner.os_update.context("OS updater upgrade required: legacy updater cannot apply Debian/kernel releases; provision the supported protected updater first")?
            .require_plan(&required.plan_sha256)?;
    }
    let stage: D09StagingGeneration = serde_json::from_slice(
        &fs::read(data_dir.join("update-staging").join(STAGED_COMPLETE_MARKER)).await?,
    )
    .context("staging lacks an exact D09 generation; download again")?;
    anyhow::ensure!(
        stage.release_identity == selected,
        "staging generation differs from selected manifest"
    );
    crate::d09_lifecycle::prepare_apply(&selected, &stage.generation).await?;
    Ok("protected")
}

/// Canonical archive-domain identity shared with d09_wire.release_digest.
/// The external admission binds this to protected extracted object digests;
/// an archive SHA256 is never treated as a frontend directory digest.
fn d09_release_identity(manifest: &UpdateManifest) -> Result<String> {
    validate_os_release(manifest)?;
    let token = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
    };
    anyhow::ensure!(token(&manifest.version), "invalid release version");
    anyhow::ensure!(
        !manifest.components.is_empty() && manifest.components.len() <= 16,
        "invalid component count"
    );
    let mut components = manifest
        .components
        .iter()
        .map(|c| {
            anyhow::ensure!(
                token(&c.name) && token(&c.new_version),
                "invalid component identity"
            );
            anyhow::ensure!(
                c.sha256.len() == 64
                    && c.sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid component digest"
            );
            anyhow::ensure!(
                c.size_bytes > 0 && c.size_bytes <= 9007199254740991,
                "invalid component size"
            );
            Ok((&c.name, &c.new_version, &c.sha256, c.size_bytes))
        })
        .collect::<Result<Vec<_>>>()?;
    components.sort_by(|a, b| a.0.cmp(b.0));
    anyhow::ensure!(
        components.windows(2).all(|w| w[0].0 != w[1].0),
        "duplicate component"
    );
    Ok(serde_json::to_string(&(&manifest.version, components))?)
}

/// Pure staging validation. Do not use load_state here: its version/flag repair
/// writes state, which must not precede acquisition of the protected D09 owner.
async fn validate_staged_update(data_dir: &Path) -> Result<UpdateManifest> {
    let staging_dir = data_dir.join("update-staging");
    if !staging_dir.exists() {
        anyhow::bail!("Update not staged — download it first, then apply.");
    }

    // Gate 1: the completion marker is written only after EVERY component
    // downloaded and hash-verified. A staging dir without it is a partial
    // or in-flight download — exactly what got installed on .198.
    if !has_staged_update(data_dir).await {
        anyhow::bail!(
            "Update download was incomplete (no completion marker) — download the update again before applying"
        );
    }

    // Gate 2: re-verify the actual staged bytes against the manifest.
    let state: UpdateState = serde_json::from_slice(
        &fs::read(data_dir.join(UPDATE_STATE_FILE))
            .await
            .context("Reading update state")?,
    )
    .context("Parsing update state")?;
    let manifest = authenticated_state_manifest(&state)?;
    verify_staged_components(&staging_dir, &manifest).await?;
    Ok(manifest)
}

/// Fixed root preparation entry point. It authenticates and snapshots public
/// application bytes; it cannot activate a release or change an OS transaction.
pub(crate) fn prepare_public_update_owner() -> Result<()> {
    anyhow::ensure!(
        unsafe { libc::geteuid() } == 0,
        "root update preparation required"
    );
    let status = public_owner_python_command()?
        .args([
            "-I",
            "-c",
            include_str!("../../../scripts/public_update_prepare.py"),
        ])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", "/nonexistent")
        .env("LANG", "C")
        .status()?;
    anyhow::ensure!(status.success(), "public update preparation refused");
    Ok(())
}

/// The installed binary supplies the worker source. Candidate archives never
/// supply root-executed activation or recovery code.
pub(crate) fn public_update_owner(args: &[String]) -> Result<()> {
    anyhow::ensure!(
        unsafe { libc::geteuid() } == 0,
        "root public update owner required"
    );
    anyhow::ensure!(
        valid_public_owner_arguments(&args.iter().map(String::as_str).collect::<Vec<_>>()),
        "invalid public update owner command"
    );
    let preparation = include_str!("../../../scripts/public_update_prepare.py")
        .rsplit_once("\nif __name__ == '__main__':")
        .context("preparation entry point missing")?
        .0;
    let prerequisites = format!(
        "import types\n_runtime_prerequisites = types.ModuleType('embedded_runtime_prerequisites')\nexec({}, _runtime_prerequisites.__dict__)\n",
        serde_json::to_string(include_str!("../../../scripts/runtime_prerequisites.py"))?
    );
    let bundle = format!(
        "{}\n{}\n{}\n{}\n{}",
        preparation,
        include_str!("../../../scripts/public_update_runtime.py"),
        include_str!("../../../scripts/public_update_adopt.py"),
        prerequisites,
        include_str!("../../../scripts/public_update_worker.py")
    );
    let code = format!("BUNDLE = {}\n{}", serde_json::to_string(&bundle)?, bundle);
    let status = run_public_owner_python(&code, args)?;
    anyhow::ensure!(
        status.success(),
        "public application owner refused or failed; protected evidence retained"
    );
    Ok(())
}

// Sudo inherits the daemon's ProtectSystem mount namespace. The fixed root
// CLI must cross that boundary itself before touching protected owner custody.
// No executable, environment assignment or unit option comes from the caller.
fn public_owner_host_python_command() -> std::process::Command {
    let mut command = std::process::Command::new("/usr/bin/systemd-run");
    command.args([
        "--wait",
        "--quiet",
        "--collect",
        "--pipe",
        "--expand-environment=no",
        "--",
        "/usr/bin/env",
        "-i",
        "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
        "HOME=/nonexistent",
        "LANG=C",
        "LC_ALL=C",
        "/usr/bin/python3",
    ]);
    command
}

fn public_owner_python_command() -> Result<std::process::Command> {
    #[cfg(not(test))]
    {
        ensure!(
            unsafe { libc::geteuid() } == 0,
            "root public owner required"
        );
        Ok(public_owner_host_python_command())
    }
    #[cfg(test)]
    {
        // Unit tests never escape the mandatory private execution namespace.
        ensure!(
            std::env::var("ARCHY_TEST_ISOLATED").as_deref() == Ok("1"),
            "Host-operation tests require scripts/test-backend-isolated.sh"
        );
        Ok(std::process::Command::new("/usr/bin/python3"))
    }
}

fn run_public_owner_python(code: &str, args: &[String]) -> Result<std::process::ExitStatus> {
    use std::io::Write;
    use std::process::Stdio;

    // The bundled owner exceeds Linux's per-argument limit once BUNDLE embeds
    // its recovery source. Keep trusted source in an anonymous pipe, not argv
    // or a mutable executable file. Python retains the same sys.argv[1:] API.
    let mut child = public_owner_python_command()?
        .args(["-I", "-"])
        .args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", "/nonexistent")
        .env("LANG", "C")
        .stdin(Stdio::piped())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .context("owner source pipe missing")?
        .write_all(code.as_bytes());
    if let Err(error) = written {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("write trusted public owner source");
    }
    child.wait().context("wait for public owner")
}

#[cfg(test)]
mod public_owner_transport_tests {
    use super::run_public_owner_python;

    #[test]
    fn public_owner_transport_uses_only_typed_noninteractive_sudo() {
        let identity = "a".repeat(64);
        for args in [
            vec!["/usr/local/bin/archipelago", "public-update-prepare-v1"],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "status",
            ],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "adopt",
            ],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "submit",
                identity.as_str(),
            ],
        ] {
            let command = super::public_owner_sudo_command(&args).unwrap();
            assert_eq!(command.as_std().get_program(), "/usr/bin/sudo");
            let mut expected = vec!["-n", "--"];
            expected.extend(args);
            assert_eq!(command.as_std().get_args().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn public_owner_transport_rejects_untyped_commands_and_worker_modes() {
        for args in [
            vec![],
            vec!["/bin/sh", "-c", "true"],
            vec!["/usr/bin/systemd-run", "/usr/bin/true"],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-prepare-v1",
                "extra",
            ],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "apply",
            ],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "run",
            ],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "status",
                "extra",
            ],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "submit",
                "../../other",
            ],
            vec![
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "check-retention-budget",
                "-1",
            ],
        ] {
            assert!(super::public_owner_sudo_command(&args).is_err(), "{args:?}");
        }
        for identity in ["A".repeat(64), "a".repeat(63), "a".repeat(65)] {
            assert!(!super::valid_public_owner_arguments(&["submit", &identity]));
        }
        assert!(!super::valid_public_owner_arguments(&[
            "check-retention-budget",
            &"9".repeat(21)
        ]));
    }

    #[test]
    fn public_owner_host_worker_program_and_environment_are_fixed() {
        let command = super::public_owner_host_python_command();
        assert_eq!(command.get_program(), "/usr/bin/systemd-run");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "--wait",
                "--quiet",
                "--collect",
                "--pipe",
                "--expand-environment=no",
                "--",
                "/usr/bin/env",
                "-i",
                "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
                "HOME=/nonexistent",
                "LANG=C",
                "LC_ALL=C",
                "/usr/bin/python3",
            ]
        );
    }

    #[tokio::test]
    async fn public_owner_preparation_rejects_oversized_input_before_execution() {
        let error = super::host_sudo_output_with_input(&[], &vec![0; 65537])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("oversized preparation request"));
    }

    #[test]
    fn owner_source_larger_than_linux_argument_limit_executes() {
        let code = format!(
            "#{}\nimport sys\nassert sys.flags.isolated == 1\nassert sys.argv[1:] == ['status']\n",
            "x".repeat(256 * 1024)
        );
        assert!(run_public_owner_python(&code, &["status".into()])
            .unwrap()
            .success());
    }

    #[test]
    fn owner_failure_is_not_reported_as_success() {
        let status = run_public_owner_python("raise SystemExit(23)\n", &["status".into()]).unwrap();
        assert_eq!(status.code(), Some(23));
    }
}

/// Rollback to the previous version from backup.
pub async fn rollback_update(_data_dir: &Path) -> Result<()> {
    if public_admission::selected_runtime_mode()? == public_admission::RuntimeMode::Legacy {
        return public_admission::request_recovery().await;
    }
    crate::d09_lifecycle::recover("manual")
        .await
        .context("D09 manual recovery")?;
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub components_downloaded: usize,
    pub staging_dir: String,
}

/// Set the update schedule preference.
pub async fn set_schedule(data_dir: &Path, schedule: UpdateSchedule) -> Result<()> {
    let mut state = load_state(data_dir).await?;
    state.schedule = schedule;
    save_state(data_dir, &state).await?;
    info!(schedule = ?schedule, "Update schedule changed");
    Ok(())
}

/// Get the current schedule.
pub async fn get_schedule(data_dir: &Path) -> Result<UpdateSchedule> {
    let state = load_state(data_dir).await?;
    Ok(state.schedule)
}

/// Background update scheduler. Runs in a loop, checking/applying based on schedule.
/// Call this once at startup via `tokio::spawn`.
/// Apply per-app auto-update-to-latest for apps the runner opted in
/// (`docs/bitcoin-multi-version-design.md` §3 Phase 3). Independent of the
/// binary OTA schedule below. Conservative: only upgrades an app when the fresh
/// catalog actually advertises a newer image than the one running, and only via
/// the orchestrator's normal upgrade lifecycle (the same safe path as the
/// manual "Update" button). Pinned apps are excluded upstream in
/// `auto_update_apps()`. Best-effort — failures are logged, never fatal.
async fn apply_per_app_auto_updates(
    orchestrator: &Option<std::sync::Arc<dyn crate::container::traits::ContainerOrchestrator>>,
) {
    let Some(orchestrator) = orchestrator.as_ref() else {
        return;
    };
    for app_id in crate::container::version_config::auto_update_apps() {
        // Determine the version actually running by inspecting the backend
        // container's image. Skip when not installed / unreadable.
        let running_image = ["", "archy-"]
            .iter()
            .map(|p| format!("{p}{app_id}"))
            .collect::<Vec<_>>();
        let mut current_image = None;
        for name in &running_image {
            if let Ok(out) = tokio::process::Command::new("podman")
                .args(["inspect", name, "--format", "{{.ImageName}}"])
                .output()
                .await
            {
                if out.status.success() {
                    let img = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !img.is_empty() {
                        current_image = Some(img);
                        break;
                    }
                }
            }
        }
        let Some(current_image) = current_image else {
            continue;
        };
        // Only act when the catalog advertises a genuine update over what's
        // running (this also re-checks the pin guard inside the helper).
        if crate::container::app_catalog::available_update_for_app(&app_id, &current_image)
            .is_none()
        {
            continue;
        }
        info!(
            "auto-update: {} has a newer catalog image (running {}), upgrading",
            app_id, current_image
        );
        match orchestrator.upgrade(&app_id).await {
            Ok(()) => info!("auto-update: {} upgraded to catalog latest", app_id),
            Err(e) => warn!("auto-update: {} upgrade failed: {}", app_id, e),
        }
    }
}

/// Reload after every successful refresh, including unchanged bytes: the cache
/// may have been written before a previous reload failed. Auto-updates only run
/// when the catalog and the orchestrator's manifests are ready together.
async fn reload_catalog_manifests(
    _refresh: crate::container::app_catalog::CatalogRefresh,
    orchestrator: &Option<std::sync::Arc<dyn crate::container::traits::ContainerOrchestrator>>,
) -> bool {
    let Some(orch) = orchestrator else {
        return false;
    };
    match orch.reload_manifests().await {
        Ok(n) => {
            info!("Update scheduler: refreshed catalog, reloaded {n} manifest(s)");
            true
        }
        Err(e) => {
            warn!("Update scheduler: manifest reload failed; skipping auto-updates: {e}");
            false
        }
    }
}

pub async fn run_update_scheduler(
    data_dir: std::path::PathBuf,
    orchestrator: Option<std::sync::Arc<dyn crate::container::traits::ContainerOrchestrator>>,
) {
    use tokio::time::{interval, Duration};

    // Check every hour; act based on schedule setting
    let mut tick = interval(Duration::from_secs(3600));

    // Refresh the app catalog once at startup so per-app "update available"
    // badges appear without waiting for the first hourly tick.
    match crate::container::app_catalog::refresh_catalog(&data_dir).await {
        Ok(refresh) => {
            reload_catalog_manifests(refresh, &orchestrator).await;
        }
        Err(e) => debug!(
            "Update scheduler: initial app-catalog refresh failed: {}",
            e
        ),
    }

    loop {
        tick.tick().await;

        // Housekeeping is independent of automatic update installation. The
        // fixed root owner refuses pending/failed transactions and preserves
        // the current rollback slot. This also handles the first upgrade from
        // an older worker that did not yet perform post-commit retention.
        if !crate::host_access::installed()
            && Path::new("/var/lib/archipelago-public-transactions/current").exists()
        {
            match host_sudo(&[
                "/usr/local/bin/archipelago",
                "public-update-owner-v1",
                "maintain-retention",
            ])
            .await
            {
                Ok(status) if status.success() => {}
                Ok(_) => warn!("Automatic OTA retention refused; recovery evidence preserved"),
                Err(error) => warn!("Automatic OTA retention deferred: {error}"),
            }
        }

        // App-catalog refresh is INDEPENDENT of the OTA schedule below: it only
        // populates per-app update availability (the "Update" button still has
        // to be clicked — nothing auto-applies). Best-effort; on failure the
        // previously cached catalog stays in place (origin-always-wins).
        // A changed catalog also reloads the orchestrator's manifest overlay so
        // catalog-shipped manifest fixes apply without a service restart.
        let catalog_ready = match crate::container::app_catalog::refresh_catalog(&data_dir).await {
            Ok(refresh) => reload_catalog_manifests(refresh, &orchestrator).await,
            Err(e) => {
                debug!(
                    "Update scheduler: app-catalog refresh failed; skipping auto-updates: {}",
                    e
                );
                false
            }
        };

        // Per-app updates require fresh, loaded manifests; a failed refresh
        // may still show cached badges but must not trigger container changes.
        if catalog_ready {
            apply_per_app_auto_updates(&orchestrator).await;
        }

        let state = match load_state(&data_dir).await {
            Ok(s) => s,
            Err(e) => {
                debug!("Update scheduler: failed to load state: {}", e);
                continue;
            }
        };

        match state.schedule {
            UpdateSchedule::Manual => {
                debug!("Update scheduler: manual mode, skipping");
                continue;
            }
            UpdateSchedule::DailyCheck => {
                // Only check once per day
                if let Some(ref last) = state.last_check {
                    if let Ok(last_time) = chrono::DateTime::parse_from_rfc3339(last) {
                        let elapsed = chrono::Utc::now() - last_time.with_timezone(&chrono::Utc);
                        if elapsed.num_hours() < 24 {
                            debug!("Update scheduler: checked recently, skipping");
                            continue;
                        }
                    }
                }
                info!("Update scheduler: running daily check");
                if let Err(e) = check_for_updates(&data_dir).await {
                    debug!("Update scheduler: check failed: {}", e);
                }
            }
            UpdateSchedule::AutoApply => {
                // Auto-apply: check, download, and apply during 3 AM window
                let hour = chrono::Local::now().hour();
                if hour != 3 {
                    // Still do daily check outside the window
                    if let Some(ref last) = state.last_check {
                        if let Ok(last_time) = chrono::DateTime::parse_from_rfc3339(last) {
                            let elapsed =
                                chrono::Utc::now() - last_time.with_timezone(&chrono::Utc);
                            if elapsed.num_hours() < 24 {
                                continue;
                            }
                        }
                    }
                    info!("Update scheduler: auto-apply check (outside window)");
                    if let Err(e) = check_for_updates(&data_dir).await {
                        debug!("Update scheduler: check failed: {}", e);
                    }
                    continue;
                }

                // 3 AM — check, download, and apply
                info!("Update scheduler: 3 AM auto-apply window");
                match check_for_updates(&data_dir).await {
                    Ok(s) if s.available_update.is_some() => {
                        if !s.manifest_signed {
                            // Unattended apply of an unauthenticated manifest is
                            // the §A supply-chain hole: a mirror/MITM could ship
                            // an arbitrary root binary fleet-wide at 3 AM. Manual
                            // apply from the UI remains possible during the
                            // signing-migration window; auto-apply does not.
                            warn!(
                                available = %s
                                    .available_update
                                    .as_ref()
                                    .map(|m| m.version.as_str())
                                    .unwrap_or("?"),
                                "Update scheduler: manifest is not signed by the \
                                 release root — refusing unattended auto-apply"
                            );
                            continue;
                        }
                        info!("Update scheduler: downloading update");
                        if let Err(e) = download_update(&data_dir).await {
                            debug!("Update scheduler: download failed: {}", e);
                            continue;
                        }
                        info!("Update scheduler: applying update");
                        if let Err(e) = apply_update(&data_dir).await {
                            debug!("Update scheduler: apply failed: {}", e);
                            continue;
                        }
                        info!(
                            "Update scheduler: update applied, restart scheduled by apply_update"
                        );
                        // apply_update has already spawned a 2s-delayed
                        // `systemctl restart archipelago`. Don't call
                        // std::process::exit here — that kills the runtime
                        // before the spawned restart task runs, and since
                        // the unit is Restart=on-failure a clean exit(0)
                        // leaves the service dead. Fall through; the
                        // scheduled restart will bring us back cleanly.
                        return;
                    }
                    Ok(_) => {
                        debug!("Update scheduler: no update available");
                    }
                    Err(e) => {
                        debug!("Update scheduler: check failed: {}", e);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn durable_apply_joins_duplicate_and_survives_a_disconnected_caller() {
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (finish, proceed) = tokio::sync::oneshot::channel();
        let first_slot = slot.clone();
        let first = tokio::spawn(async move {
            join_public_apply(&first_slot, "a".into(), async move {
                entered.send(()).unwrap();
                proceed.await?;
                Ok("public")
            })
            .await
        });
        ready.await.unwrap();
        first.abort();
        let _ = first.await;
        assert!(join_public_apply(&slot, "b".into(), async {
            panic!("wrong release was submitted")
        })
        .await
        .is_err());
        let second_slot = slot.clone();
        let (joined, seen) = tokio::sync::oneshot::channel();
        let second = tokio::spawn(async move {
            let future = join_public_apply(&second_slot, "a".into(), async {
                panic!("duplicate submission")
            });
            tokio::pin!(future);
            tokio::select! {
                biased;
                result = &mut future => panic!("premature acknowledgement: {result:?}"),
                _ = std::future::ready(()) => { joined.send(()).unwrap(); }
            }
            future.await
        });
        seen.await.unwrap();
        finish.send(()).unwrap();
        assert_eq!(second.await.unwrap().unwrap(), "public");
        let failure =
            join_public_apply(&slot, "b".into(), async { anyhow::bail!("owner refused") }).await;
        assert!(failure.unwrap_err().to_string().contains("owner refused"));
    }

    fn sample_manifest_value() -> serde_json::Value {
        serde_json::json!({
            "architecture": std::env::consts::ARCH,
            "version": "9.9.9",
            "release_date": "2026-07-02",
            "changelog": ["test release"],
            "components": [{
                "name": "archipelago",
                "current_version": "0.0.0",
                "new_version": "9.9.9",
                "download_url": "http://example.invalid/archipelago",
                "sha256": "00",
                "size_bytes": 1
            }]
        })
    }

    #[test]
    fn architecture_rejects_signed_cross_target_offers_and_cached_mirrors() {
        let mut raw = sample_manifest_value();
        raw["architecture"] = if std::env::consts::ARCH == "aarch64" {
            "x86_64"
        } else {
            "aarch64"
        }
        .into();
        let signed = sign_value(&test_release_key(), raw);
        assert!(parse_and_verify_manifest(signed.clone())
            .unwrap_err()
            .to_string()
            .contains("architecture"));
        for mirror in [
            None,
            Some("https://operator-mirror.invalid/manifest.json".to_string()),
        ] {
            let mut offered: UpdateManifest = serde_json::from_value(signed.clone()).unwrap();
            if let Some(url) = &mirror {
                rewrite_manifest_origins(&mut offered, url);
            }
            let state = UpdateState {
                available_update: Some(offered),
                manifest_signed: true,
                manifest_document: Some(signed.clone()),
                manifest_mirror: mirror,
                ..UpdateState::default()
            };
            assert!(authenticated_state_manifest(&state)
                .unwrap_err()
                .to_string()
                .contains("architecture"));
        }
    }

    #[tokio::test]
    async fn architecture_rejects_correctly_signed_wrong_elf_before_apply() {
        use sha2::Digest;
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("update-staging");
        fs::create_dir(&stage).await.unwrap();
        let other = if std::env::consts::ARCH == "aarch64" {
            "x86_64"
        } else {
            "aarch64"
        };
        let bytes = architecture::tests::elf(other);
        let mut raw = sample_manifest_value();
        raw["components"][0]["sha256"] = hex::encode(sha2::Sha256::digest(&bytes)).into();
        raw["components"][0]["size_bytes"] = (bytes.len() as u64).into();
        let signed = sign_value(&test_release_key(), raw);
        let (offered, _) = parse_and_verify_manifest(signed.clone()).unwrap();
        let state = UpdateState {
            available_update: Some(offered),
            manifest_signed: true,
            manifest_document: Some(signed),
            ..UpdateState::default()
        };
        save_state(dir.path(), &state).await.unwrap();
        fs::write(stage.join("archipelago"), &bytes).await.unwrap();
        fs::write(stage.join(STAGED_COMPLETE_MARKER), b"complete")
            .await
            .unwrap();
        let before = fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap();
        assert!(apply_update(dir.path())
            .await
            .unwrap_err()
            .to_string()
            .contains("compatible ELF64"));
        assert_eq!(fs::read(stage.join("archipelago")).await.unwrap(), bytes);
        assert_eq!(
            fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap(),
            before
        );
    }

    #[test]
    fn architecture_operator_url_override_cannot_bypass_target_check() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "update::tests::architecture_override_child",
                "--ignored",
                "--test-threads=1",
            ])
            .env("ARCHY_ARCH_OVERRIDE_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    #[ignore = "isolated subprocess owns its URL override environment"]
    async fn architecture_override_child() {
        assert_eq!(
            std::env::var("ARCHY_ARCH_OVERRIDE_CHILD").as_deref(),
            Ok("1")
        );
        let mut offer = d09_manifest("999.0.0");
        offer.architecture = Some(
            if std::env::consts::ARCH == "aarch64" {
                "x86_64"
            } else {
                "aarch64"
            }
            .into(),
        );
        let (url, _, release, server) = d09_offer_server(&offer).await;
        std::env::set_var("ARCHIPELAGO_UPDATE_URL", url);
        release.send(()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let state = check_for_updates(dir.path()).await.unwrap();
        assert!(state.available_update.is_none());
        assert!(!dir.path().join("update-staging").exists());
        server.await.unwrap();
        std::env::remove_var("ARCHIPELAGO_UPDATE_URL");
    }

    /// Same key + env-pin convention as `trust::signed_doc::tests` — every
    /// caller pins the identical value, so parallel tests stay consistent.
    fn test_release_key() -> ed25519_dalek::SigningKey {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        std::env::set_var(
            "ARCHY_RELEASE_ROOT_PUBKEY",
            hex::encode(key.verifying_key().to_bytes()),
        );
        key
    }

    fn sign_value(
        key: &ed25519_dalek::SigningKey,
        mut doc: serde_json::Value,
    ) -> serde_json::Value {
        let (sig, did) = crate::trust::signed_doc::sign_detached(key, &doc).unwrap();
        let obj = doc.as_object_mut().unwrap();
        obj.insert("signed_by".into(), serde_json::json!(did));
        obj.insert("signature".into(), serde_json::json!(sig));
        doc
    }

    #[test]
    fn unsigned_manifest_is_rejected() {
        assert!(parse_and_verify_manifest(sample_manifest_value()).is_err());
    }

    #[test]
    fn anchor_signed_manifest_reports_signed() {
        let key = test_release_key();
        let doc = sign_value(&key, sample_manifest_value());
        let (manifest, signed) = parse_and_verify_manifest(doc).unwrap();
        assert_eq!(manifest.version, "9.9.9");
        assert!(signed);
    }

    #[test]
    fn tampered_signed_manifest_is_rejected() {
        let key = test_release_key();
        let mut doc = sign_value(&key, sample_manifest_value());
        // Version swap after signing — exactly what a malicious mirror would do.
        doc.as_object_mut()
            .unwrap()
            .insert("version".into(), serde_json::json!("99.0.0"));
        assert!(parse_and_verify_manifest(doc).is_err());
    }

    #[test]
    fn stripped_wrong_key_and_mixed_manifest_documents_are_rejected() {
        let key = test_release_key();
        let signed = sign_value(&key, sample_manifest_value());
        let mut stripped = signed.clone();
        stripped.as_object_mut().unwrap().remove("signature");
        assert!(parse_and_verify_manifest(stripped).is_err());
        let wrong = ed25519_dalek::SigningKey::from_bytes(&[19; 32]);
        assert!(parse_and_verify_manifest(sign_value(&wrong, sample_manifest_value())).is_err());
        let (manifest, _) = parse_and_verify_manifest(signed.clone()).unwrap();
        let mut state = UpdateState {
            available_update: Some(manifest),
            manifest_signed: true,
            manifest_document: Some(signed),
            ..UpdateState::default()
        };
        assert!(authenticated_state_manifest(&state).is_ok());
        state.available_update.as_mut().unwrap().components[0].sha256 = "bad".into();
        assert!(authenticated_state_manifest(&state).is_err());
        state.manifest_document = None;
        assert!(
            authenticated_state_manifest(&state).is_err(),
            "UI boolean cannot replace signed evidence"
        );
    }

    #[tokio::test]
    async fn authenticated_os_and_app_staging_and_rejected_downloads_preserve_evidence() {
        use sha2::Digest;
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let key = test_release_key();
        for with_os in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let staging = dir.path().join("update-staging");
            fs::create_dir_all(&staging).await.unwrap();
            let elf = architecture::tests::elf(std::env::consts::ARCH);
            let bytes = elf.as_slice();
            let mut raw = sample_manifest_value();
            raw["components"][0]["sha256"] = hex::encode(sha2::Sha256::digest(bytes)).into();
            raw["components"][0]["size_bytes"] = (bytes.len() as u64).into();
            if with_os {
                let mut plan = raw["components"][0].clone();
                plan["name"] = OS_PLAN_COMPONENT.into();
                raw["os_update"] = serde_json::json!({"version":1,"plan_sha256":plan["sha256"]});
                raw["components"].as_array_mut().unwrap().push(plan);
                fs::write(staging.join(OS_PLAN_COMPONENT), bytes)
                    .await
                    .unwrap();
            }
            let signed = sign_value(&key, raw.clone());
            let (mut manifest, _) = parse_and_verify_manifest(signed.clone()).unwrap();
            let mirror = "https://mirror.invalid/manifest.json";
            rewrite_manifest_origins(&mut manifest, mirror);
            let state = UpdateState {
                available_update: Some(manifest),
                manifest_mirror: Some(mirror.into()),
                manifest_document: Some(signed.clone()),
                manifest_signed: true,
                update_in_progress: true,
                ..UpdateState::default()
            };
            fs::write(staging.join("archipelago"), bytes).await.unwrap();
            fs::write(staging.join(STAGED_COMPLETE_MARKER), b"complete")
                .await
                .unwrap();
            save_state(dir.path(), &state).await.unwrap();
            assert!(validate_staged_update(dir.path()).await.is_ok());
            let mut tampered = signed.clone();
            tampered["components"][0]["sha256"] = "0".repeat(64).into();
            let mut stripped = signed.clone();
            stripped.as_object_mut().unwrap().remove("signature");
            let wrong = sign_value(
                &ed25519_dalek::SigningKey::from_bytes(&[19; 32]),
                raw.clone(),
            );
            for document in [None, Some(raw), Some(stripped), Some(tampered), Some(wrong)] {
                let mut rejected = state.clone();
                rejected.manifest_document = document;
                save_state(dir.path(), &rejected).await.unwrap();
                let before = fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap();
                assert!(download_update(dir.path()).await.is_err());
                assert!(validate_staged_update(dir.path()).await.is_err());
                assert_eq!(
                    fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap(),
                    before
                );
                assert_eq!(fs::read(staging.join("archipelago")).await.unwrap(), bytes);
                assert_eq!(
                    fs::read(staging.join(STAGED_COMPLETE_MARKER))
                        .await
                        .unwrap(),
                    b"complete"
                );
                assert!(!staging.join(STAGED_ATTEMPT_MARKER).exists());
            }
        }
    }

    #[test]
    fn test_update_schedule_default_is_daily_check() {
        let schedule = UpdateSchedule::default();
        assert_eq!(schedule, UpdateSchedule::DailyCheck);
    }

    #[test]
    fn test_manifest_origin_parses_https() {
        assert_eq!(
            manifest_origin(
                "https://releases.example.com/lfg2025/archy/raw/branch/main/releases/manifest.json"
            ),
            Some("https://releases.example.com".to_string())
        );
    }

    #[test]
    fn test_manifest_origin_parses_http_with_port() {
        assert_eq!(
            manifest_origin(
                "http://23.182.128.160:3000/lfg2025/archy/raw/branch/main/releases/manifest.json"
            ),
            Some("http://23.182.128.160:3000".to_string())
        );
    }

    #[test]
    fn test_manifest_origin_rejects_garbage() {
        assert_eq!(manifest_origin("not a url"), None);
        assert_eq!(manifest_origin("ftp://releases.example.com/x"), None);
    }

    #[test]
    fn test_rewrite_manifest_origins_swaps_all_components() {
        let mut manifest = UpdateManifest {
            architecture: Some(std::env::consts::ARCH.into()),
            os_update: None,
            version: "1.7.26-alpha".into(),
            release_date: "2026-04-21".into(),
            changelog: vec![],
            components: vec![
                ComponentUpdate {
                    name: "archipelago".into(),
                    current_version: "1.7.25-alpha".into(),
                    new_version: "1.7.26-alpha".into(),
                    download_url: "https://releases.example.com/lfg2025/archy/raw/branch/main/releases/v1.7.26-alpha/archipelago".into(),
                    sha256: "x".into(),
                    size_bytes: 1,
                    blake3: None,
                },
                ComponentUpdate {
                    name: "frontend".into(),
                    current_version: "1.7.25-alpha".into(),
                    new_version: "1.7.26-alpha".into(),
                    download_url: "https://releases.example.com/lfg2025/archy/raw/branch/main/releases/v1.7.26-alpha/frontend.tar.gz".into(),
                    sha256: "y".into(),
                    size_bytes: 2,
                    blake3: None,
                },
            ],
        };
        rewrite_manifest_origins(
            &mut manifest,
            "http://23.182.128.160:3000/lfg2025/archy/raw/branch/main/releases/manifest.json",
        );
        assert_eq!(
            manifest.components[0].download_url,
            "http://23.182.128.160:3000/lfg2025/archy/raw/branch/main/releases/v1.7.26-alpha/archipelago"
        );
        assert_eq!(
            manifest.components[1].download_url,
            "http://23.182.128.160:3000/lfg2025/archy/raw/branch/main/releases/v1.7.26-alpha/frontend.tar.gz"
        );
    }

    #[tokio::test]
    async fn test_load_mirrors_returns_defaults_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let list = load_mirrors(dir.path()).await.unwrap();
        // The named https origin is the ONLY default since 2026-08-11:
        // bare-IP origins were retired from the update registry (the IP
        // twin bought DNS/TLS-broken recovery, deliberately given up).
        assert_eq!(list.len(), 1);
        assert!(
            list[0]
                .url
                .starts_with("https://source.archipelago-foundation.org/"),
            "the named origin must be primary, got {}",
            list[0].url
        );
        assert!(
            !list.iter().any(|m| m.url.contains("git.tx1138.com")),
            "tx1138 was retired as a release server and must not be a default mirror"
        );
        assert!(
            !list.iter().any(|m| m.url.contains("146.59.87.168")),
            "bare-IP origins were retired 2026-08-11 and must not be defaults"
        );
    }

    #[tokio::test]
    async fn test_load_mirrors_strips_retired_tx1138_mirror() {
        // A node that was running before tx1138 was retired has it baked
        // into its saved mirror list. load_mirrors must strip it on load.
        let dir = tempfile::tempdir().unwrap();
        let saved = vec![
            UpdateMirror {
                url: DEFAULT_UPDATE_MANIFEST_URL.to_string(),
                label: "Server 1 (OVH)".to_string(),
            },
            UpdateMirror {
                // Deliberately the retired host: this fixture exists to prove
                // load_mirrors strips it.
                url: "https://git.tx1138.com/lfg2025/archy/raw/branch/main/releases/manifest.json"
                    .to_string(),
                label: "Server 2 (tx1138)".to_string(),
            },
        ];
        save_mirrors(dir.path(), &saved).await.unwrap();
        let list = load_mirrors(dir.path()).await.unwrap();
        assert!(
            !list.iter().any(|m| m.url.contains("git.tx1138.com")),
            "retired tx1138 mirror should be stripped on load; got {:?}",
            list
        );
        assert!(
            !list.iter().any(|m| m.url.contains("146.59.87.168")),
            "the bare-IP twin is retired too and must be stripped on load; got {:?}",
            list
        );
    }

    #[tokio::test]
    async fn test_save_and_load_mirrors_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let list = vec![UpdateMirror {
            url: "https://example.com/m.json".into(),
            label: "Example".into(),
        }];
        save_mirrors(dir.path(), &list).await.unwrap();
        let back = load_mirrors(dir.path()).await.unwrap();
        // load_mirrors merges in any missing default mirrors so a node
        // that explicitly added a single custom mirror still gets the
        // built-in OVH default. The custom mirror is preserved.
        assert!(
            back.iter().any(|m| m.url == "https://example.com/m.json"),
            "custom mirror should round-trip; got {:?}",
            back
        );
        for def in default_mirrors() {
            assert!(
                back.iter().any(|m| m.url == def.url),
                "default mirror {} should be present after load; got {:?}",
                def.url,
                back
            );
        }
    }

    #[test]
    fn test_update_state_default_values() {
        let state = UpdateState::default();
        assert_eq!(state.current_version, env!("CARGO_PKG_VERSION"));
        assert!(state.last_check.is_none());
        assert!(state.available_update.is_none());
        assert!(!state.update_in_progress);
        assert!(!state.rollback_available);
        assert_eq!(state.schedule, UpdateSchedule::DailyCheck);
    }

    #[test]
    fn test_update_state_serialization_roundtrip() {
        let state = UpdateState {
            current_version: "0.2.0".to_string(),
            last_check: Some("2025-01-01T00:00:00Z".to_string()),
            available_update: None,
            update_in_progress: false,
            rollback_available: true,
            schedule: UpdateSchedule::AutoApply,
            manifest_mirror: None,
            manifest_signed: false,
            manifest_document: None,
            runtime_prerequisites: None,
            application_transaction: None,
        };
        let json = serde_json::to_string(&state).unwrap();
        let deserialized: UpdateState = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.current_version, "0.2.0");
        assert!(deserialized.rollback_available);
        assert_eq!(deserialized.schedule, UpdateSchedule::AutoApply);
    }

    #[test]
    fn test_update_schedule_serde_rename() {
        let json = serde_json::to_string(&UpdateSchedule::DailyCheck).unwrap();
        assert_eq!(json, "\"daily_check\"");
        let json = serde_json::to_string(&UpdateSchedule::Manual).unwrap();
        assert_eq!(json, "\"manual\"");
        let json = serde_json::to_string(&UpdateSchedule::AutoApply).unwrap();
        assert_eq!(json, "\"auto_apply\"");
    }

    #[test]
    fn test_update_state_schedule_defaults_on_missing_field() {
        // When schedule field is missing from JSON, it should default to DailyCheck
        let json = r#"{
            "current_version": "0.1.0",
            "last_check": null,
            "available_update": null,
            "update_in_progress": false,
            "rollback_available": false
        }"#;
        let state: UpdateState = serde_json::from_str(json).unwrap();
        assert_eq!(state.schedule, UpdateSchedule::DailyCheck);
    }

    #[test]
    fn test_parse_version_triple() {
        assert_eq!(parse_version_triple("1.7.18"), Some((1, 7, 18)));
        assert_eq!(parse_version_triple("1.7.18-alpha"), Some((1, 7, 18)));
        assert_eq!(parse_version_triple("0.0.1"), Some((0, 0, 1)));
        assert_eq!(parse_version_triple("garbage"), None);
        assert_eq!(parse_version_triple("1.2"), None);
    }

    #[test]
    fn test_is_newer() {
        assert!(is_newer("1.9.0-alpha", "1.8.22-alpha"));
        assert!(!is_newer("1.9.0-alpha", "1.9.0-alpha"));
        assert!(is_newer("1.7.19-alpha", "1.7.18-alpha"));
        assert!(is_newer("1.8.0-alpha", "1.7.99-alpha"));
        assert!(is_newer("1.7.10-alpha", "1.7.9-alpha")); // numeric, not lexical
        assert!(!is_newer("1.7.18-alpha", "1.7.18-alpha"));
        assert!(!is_newer("1.7.17-alpha", "1.7.18-alpha")); // would-be downgrade
        assert!(!is_newer("1.7.9-alpha", "1.7.10-alpha"));
    }

    #[tokio::test]
    async fn test_load_state_clears_stale_available_on_version_bump() {
        // Simulates a sideload: state file on disk says we're on
        // 1.7.16-alpha with 1.7.17-alpha staged as the pending update,
        // but the running binary is 1.7.18-alpha (skipped a version).
        // load_state must drop the stale available_update so the UI
        // doesn't offer a downgrade.
        let dir = tempfile::tempdir().unwrap();
        let stale = UpdateState {
            current_version: "1.7.16-alpha".to_string(),
            available_update: Some(UpdateManifest {
                architecture: Some(std::env::consts::ARCH.into()),
                version: "1.7.17-alpha".to_string(),
                os_update: None,
                release_date: "2026-04-20".to_string(),
                changelog: vec![],
                components: vec![],
            }),
            ..UpdateState::default()
        };
        save_state(dir.path(), &stale).await.unwrap();
        let loaded = load_state(dir.path()).await.unwrap();
        assert_eq!(loaded.current_version, env!("CARGO_PKG_VERSION"));
        assert!(
            loaded.available_update.is_none(),
            "stale available_update must be cleared after version bump"
        );
    }

    #[tokio::test]
    async fn test_load_state_creates_default_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let state = load_state(dir.path()).await.unwrap();
        assert_eq!(state.current_version, env!("CARGO_PKG_VERSION"));
        assert!(!state.update_in_progress);
        // File should now exist after load created the default
        assert!(dir.path().join(UPDATE_STATE_FILE).exists());
    }

    #[tokio::test]
    async fn test_save_and_load_state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("update-staging");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::write(staging.join("archipelago"), b"staged")
            .await
            .unwrap();
        // A *complete* staged update carries the .download-complete marker;
        // without it has_staged_update() reads the staging as partial and the
        // load_state self-heal clears update_in_progress (see #26). This test
        // simulates a complete staging, so write the marker.
        tokio::fs::write(staging.join(STAGED_COMPLETE_MARKER), b"1")
            .await
            .unwrap();
        let state = UpdateState {
            current_version: "1.0.0".to_string(),
            last_check: Some("2025-06-15T12:00:00Z".to_string()),
            available_update: Some(UpdateManifest {
                architecture: Some(std::env::consts::ARCH.into()),
                version: "1.1.0".to_string(),
                os_update: None,
                release_date: "2025-06-20".to_string(),
                changelog: vec!["Fix bugs".to_string(), "New feature".to_string()],
                components: vec![ComponentUpdate {
                    name: "archipelago".to_string(),
                    current_version: "1.0.0".to_string(),
                    new_version: "1.1.0".to_string(),
                    download_url: "https://example.com/binary".to_string(),
                    sha256: "abc123".to_string(),
                    size_bytes: 5000,
                    blake3: None,
                }],
            }),
            update_in_progress: true,
            rollback_available: false,
            schedule: UpdateSchedule::Manual,
            manifest_mirror: Some(
                "https://releases.example.com/lfg2025/archy/raw/branch/main/releases/manifest.json"
                    .to_string(),
            ),
            manifest_signed: false,
            manifest_document: None,
            runtime_prerequisites: None,
            application_transaction: None,
        };
        save_state(dir.path(), &state).await.unwrap();
        let loaded = load_state(dir.path()).await.unwrap();
        // load_state rewrites current_version to match the running
        // binary (sideload self-heal), so don't assert on the saved
        // value. The migration also clears available_update when the
        // version changes — check the other fields survived.
        assert_eq!(loaded.current_version, env!("CARGO_PKG_VERSION"));
        assert!(loaded.update_in_progress);
        assert_eq!(loaded.schedule, UpdateSchedule::Manual);
        assert!(
            loaded.available_update.is_some(),
            "retain staged identity until authenticated completion"
        );
    }

    #[tokio::test]
    async fn test_load_state_retains_unknown_in_progress_without_staging() {
        let dir = tempfile::tempdir().unwrap();
        let state = UpdateState {
            update_in_progress: true,
            ..UpdateState::default()
        };
        save_state(dir.path(), &state).await.unwrap();

        let loaded = load_state(dir.path()).await.unwrap();

        assert!(loaded.update_in_progress);
        let persisted = load_state(dir.path()).await.unwrap();
        assert!(persisted.update_in_progress);
    }

    fn d09_manifest(version: &str) -> UpdateManifest {
        UpdateManifest {
            architecture: Some(std::env::consts::ARCH.into()),
            version: version.into(),
            os_update: None,
            release_date: "fixture".into(),
            changelog: vec![],
            components: vec![ComponentUpdate {
                name: "archipelago".into(),
                current_version: "A".into(),
                new_version: version.into(),
                download_url: "https://fixture.invalid/backend".into(),
                sha256: "e".repeat(64),
                size_bytes: 1,
                blake3: None,
            }],
        }
    }

    #[tokio::test]
    async fn dashboard_staging_matches_selected_offer_and_component_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("update-staging");
        fs::create_dir(&staging).await.unwrap();
        let manifest = d09_manifest("2.1.26");
        let generation = begin_staging_generation(&staging, &manifest).await.unwrap();
        fs::write(
            staging.join(STAGED_COMPLETE_MARKER),
            serde_json::to_vec(&generation).unwrap(),
        )
        .await
        .unwrap();
        fs::write(staging.join("archipelago"), [0]).await.unwrap();
        let mut state = UpdateState {
            update_in_progress: true,
            available_update: Some(d09_manifest("2.1.28")),
            ..UpdateState::default()
        };
        assert_eq!(staged_release_identity(dir.path(), &state).await, None);
        let identity = public_release_identity(&manifest).unwrap();
        state.available_update = Some(manifest);
        assert_eq!(
            staged_release_identity(dir.path(), &state).await,
            Some(identity)
        );
        fs::write(staging.join("archipelago"), []).await.unwrap();
        assert_eq!(staged_release_identity(dir.path(), &state).await, None);
    }

    #[test]
    fn os_plan_is_bound_to_selected_release_identity() {
        let mut manifest = d09_manifest("2.0.1-alpha");
        let old = d09_release_identity(&manifest).unwrap();
        let mut component = manifest.components[0].clone();
        component.name = OS_PLAN_COMPONENT.into();
        component.sha256 = "a".repeat(64);
        manifest.components.push(component);
        assert!(d09_release_identity(&manifest).is_err());
        manifest.os_update = Some(OsUpdateRequirement {
            version: 1,
            plan_sha256: "a".repeat(64),
        });
        let selected = d09_release_identity(&manifest).unwrap();
        assert_ne!(old, selected);
        manifest.os_update.as_mut().unwrap().plan_sha256 = "b".repeat(64);
        assert!(d09_release_identity(&manifest).is_err());
        manifest.components[1].sha256 = "b".repeat(64);
        assert_ne!(selected, d09_release_identity(&manifest).unwrap());
        manifest.os_update.as_mut().unwrap().version = 2;
        assert!(d09_release_identity(&manifest).is_err());
    }

    #[test]
    fn os_signed_manifest_roundtrip_retains_identity_and_rejects_mutated_inputs() {
        // Disposable signing fixture, using the same test-only anchor as trust's
        // own tests. No release key, ceremony CLI or production artifact is used.
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        std::env::set_var(
            "ARCHY_RELEASE_ROOT_PUBKEY",
            hex::encode(key.verifying_key().to_bytes()),
        );
        let mut manifest = d09_manifest("2.0.1-alpha");
        let mut plan = manifest.components[0].clone();
        plan.name = OS_PLAN_COMPONENT.into();
        manifest.os_update = Some(OsUpdateRequirement {
            version: 1,
            plan_sha256: plan.sha256.clone(),
        });
        manifest.components.push(plan);
        let identity = d09_release_identity(&manifest).unwrap();
        let mut doc = serde_json::to_value(&manifest).unwrap();
        doc["source_commit"] = serde_json::json!("1".repeat(40));
        let (signature, signer) = crate::trust::signed_doc::sign_detached(&key, &doc).unwrap();
        doc["signature"] = serde_json::json!(signature);
        doc["signed_by"] = serde_json::json!(signer);
        let raw = serde_json::to_vec_pretty(&doc).unwrap();
        let (mut parsed, anchored) =
            parse_and_verify_manifest(serde_json::from_slice(&raw).unwrap()).unwrap();
        assert!(anchored);
        rewrite_manifest_origins(&mut parsed, "https://mirror.invalid/manifest.json");
        let state = UpdateState {
            available_update: Some(parsed),
            manifest_signed: anchored,
            ..UpdateState::default()
        };
        let restored: UpdateState =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(
            d09_release_identity(restored.available_update.as_ref().unwrap()).unwrap(),
            identity
        );
        // Mirror rewriting and mutable UI state never replace the original
        // signed document supplied to independent owner admission.
        assert!(parse_and_verify_manifest(serde_json::from_slice(&raw).unwrap()).is_ok());
        for pointer in [
            "/os_update/plan_sha256",
            "/components/1/sha256",
            "/components/0/sha256",
            "/source_commit",
        ] {
            let mut tampered = doc.clone();
            *tampered.pointer_mut(pointer).unwrap() = serde_json::json!("a".repeat(64));
            assert!(parse_and_verify_manifest(tampered).is_err(), "{pointer}");
        }
        doc.as_object_mut().unwrap().remove("signature");
        doc.as_object_mut().unwrap().remove("signed_by");
        assert!(parse_and_verify_manifest(doc).is_err());
        // App-only releases require the same authenticated signature.
        let legacy = serde_json::to_value(d09_manifest("1.9.0-alpha")).unwrap();
        assert!(parse_and_verify_manifest(legacy).is_err());
    }

    #[tokio::test]
    async fn os_unsigned_staged_release_refuses_without_changing_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = d09_manifest("2.0.1-alpha");
        let mut plan = manifest.components[0].clone();
        plan.name = OS_PLAN_COMPONENT.into();
        manifest.os_update = Some(OsUpdateRequirement {
            version: 1,
            plan_sha256: plan.sha256.clone(),
        });
        manifest.components.push(plan);
        let staging = dir.path().join("update-staging");
        fs::create_dir_all(&staging).await.unwrap();
        fs::write(staging.join("archipelago"), b"unchanged")
            .await
            .unwrap();
        fs::write(staging.join(STAGED_COMPLETE_MARKER), b"complete")
            .await
            .unwrap();
        save_state(
            dir.path(),
            &UpdateState {
                available_update: Some(manifest),
                update_in_progress: true,
                manifest_signed: false,
                manifest_document: None,
                runtime_prerequisites: None,
                application_transaction: None,
                ..UpdateState::default()
            },
        )
        .await
        .unwrap();
        let before = fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap();
        let error = validate_staged_update(dir.path()).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("require a signed release manifest"),
            "{error:#}"
        );
        assert_eq!(
            fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap(),
            before
        );
        assert_eq!(
            fs::read(staging.join("archipelago")).await.unwrap(),
            b"unchanged"
        );
        assert!(!dir.path().join("update-backup").exists());
    }

    fn d09_completed(manifest: &UpdateManifest, action: &str) -> crate::d09_lifecycle::Status {
        use sha2::{Digest, Sha256};
        crate::d09_lifecycle::Status {
            os_update: None,
            schema_version: 1,
            state: "NARROW_ACTIVATION_OBSERVED".into(),
            reason: "NONE".into(),
            transaction_id: Some("1".repeat(32)),
            target_binding_digest: "a".repeat(64),
            composition_digest: "b".repeat(64),
            receipt_digest: Some("c".repeat(64)),
            sequence: 10,
            service_invocation_id: Some("2".repeat(32)),
            observed_at: Some("fixture".into()),
            receiving_backend_sha256: "e".repeat(64),
            paired_frontend_sha256: "f".repeat(64),
            selected_release_digest: hex::encode(Sha256::digest(
                d09_release_identity(manifest).unwrap().as_bytes(),
            )),
            config_action: action.into(),
            staging_generation: Some("a".repeat(32)),
        }
    }

    fn d09_marker(manifest: &UpdateManifest, generation: &str) -> String {
        serde_json::to_string(&D09StagingGeneration {
            release_identity: d09_release_identity(manifest).unwrap(),
            generation: generation.into(),
        })
        .unwrap()
    }

    async fn d09_seed_staging(data_dir: &Path, manifest: &UpdateManifest) {
        let staging = data_dir.join("update-staging");
        fs::create_dir_all(&staging).await.unwrap();
        fs::write(
            staging.join(STAGED_COMPLETE_MARKER),
            d09_marker(manifest, &"a".repeat(32)),
        )
        .await
        .unwrap();
        fs::write(staging.join("archipelago"), b"retained generation evidence")
            .await
            .unwrap();
        save_state(
            data_dir,
            &UpdateState {
                current_version: "0.0.1".into(),
                available_update: Some(manifest.clone()),
                update_in_progress: true,
                ..UpdateState::default()
            },
        )
        .await
        .unwrap();
    }

    // Loopback only, executed inside the repository's isolated test namespace.
    // A response barrier makes the check/status ordering deterministic.
    async fn d09_offer_server(
        manifest: &UpdateManifest,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        assert!(
            std::env::var_os("ARCHIPELAGO_UPDATE_URL").is_none(),
            "fixture must not use an external override"
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/manifest.json", listener.local_addr().unwrap());
        let body = serde_json::to_vec(&sign_value(
            &test_release_key(),
            serde_json::to_value(manifest).unwrap(),
        ))
        .unwrap();
        let (arrived_tx, arrived) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![];
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
                assert!(request.len() < 16384);
            }
            let _ = arrived_tx.send(());
            release_rx.await.unwrap();
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        (url, arrived, release, task)
    }

    #[tokio::test]
    async fn d09_check_or_dismiss_before_status_uses_persisted_generation_not_offer() {
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let installed = d09_manifest(env!("CARGO_PKG_VERSION"));
        for offer in [None, Some(installed.clone()), Some(d09_manifest("999.0.0"))] {
            let dir = tempfile::tempdir().unwrap();
            d09_seed_staging(dir.path(), &installed).await;
            if let Some(remote) = offer.as_ref() {
                let (url, _, release, server) = d09_offer_server(remote).await;
                save_mirrors(
                    dir.path(),
                    &[UpdateMirror {
                        url,
                        label: "isolated".into(),
                    }],
                )
                .await
                .unwrap();
                release.send(()).unwrap();
                let checked = check_for_updates(dir.path()).await.unwrap();
                assert_eq!(
                    checked.available_update.is_some(),
                    remote.version == "999.0.0"
                );
                server.await.unwrap();
            } else {
                dismiss_update(dir.path()).await.unwrap();
            }
            let before = fs::read(
                dir.path()
                    .join("update-staging")
                    .join(STAGED_COMPLETE_MARKER),
            )
            .await
            .unwrap();
            // Same post-authentication production status path as get_status;
            // only the external authority transport is a supplied test fixture.
            for phase in ["UNKNOWN", "PENDING"] {
                let mut pending = d09_completed(&installed, "APPLY");
                pending.state = phase.into();
                assert!(
                    status_from_d09_disposition(dir.path(), Ok(pending))
                        .await
                        .unwrap()
                        .update_in_progress
                );
                assert_eq!(
                    fs::read(
                        dir.path()
                            .join("update-staging")
                            .join(STAGED_COMPLETE_MARKER)
                    )
                    .await
                    .unwrap(),
                    before
                );
            }
            let projected =
                status_from_d09_disposition(dir.path(), Ok(d09_completed(&installed, "APPLY")))
                    .await
                    .unwrap();
            assert!(!projected.update_in_progress);
            assert!(!dir.path().join("update-staging").exists());
            assert_eq!(
                projected
                    .available_update
                    .as_ref()
                    .map(|m| m.version.as_str()),
                offer
                    .as_ref()
                    .filter(|m| m.version == "999.0.0")
                    .map(|m| m.version.as_str())
            );
            if projected.available_update.is_some() {
                assert!(projected.manifest_mirror.is_some());
            }
            assert!(!load_state(dir.path()).await.unwrap().update_in_progress);
        }
    }

    #[tokio::test]
    async fn d09_inflight_check_cannot_overwrite_reconciled_flags() {
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let manifest = d09_manifest(env!("CARGO_PKG_VERSION"));
        d09_seed_staging(dir.path(), &manifest).await;
        let (url, arrived, release, server) = d09_offer_server(&manifest).await;
        save_mirrors(
            dir.path(),
            &[UpdateMirror {
                url,
                label: "isolated".into(),
            }],
        )
        .await
        .unwrap();
        let path = dir.path().to_path_buf();
        let check = tokio::spawn(async move { check_for_updates(&path).await });
        arrived.await.unwrap();
        let raw = fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap();
        let poll = status_from_d09_disposition(dir.path(), Ok(d09_completed(&manifest, "APPLY")))
            .await
            .unwrap();
        assert!(poll.update_in_progress); // check owns lock: status defers mutation
        assert_eq!(
            raw,
            fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap()
        );
        release.send(()).unwrap();
        assert!(check.await.unwrap().unwrap().available_update.is_none());
        server.await.unwrap();
        let projected =
            status_from_d09_disposition(dir.path(), Ok(d09_completed(&manifest, "APPLY")))
                .await
                .unwrap();
        assert!(!projected.update_in_progress);
        assert!(!load_state(dir.path()).await.unwrap().update_in_progress);
    }

    #[tokio::test]
    async fn d09_check_before_status_preserves_newer_download_and_interrupted_attempt() {
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let installed = d09_manifest(env!("CARGO_PKG_VERSION"));
        for replacement in [installed.clone(), d09_manifest("999.0.0")] {
            for complete in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                d09_seed_staging(dir.path(), &installed).await;
                let staging = dir.path().join("update-staging");
                // Production download boundary, before any component mutation.
                let newer = begin_staging_generation(&staging, &replacement)
                    .await
                    .unwrap();
                fs::write(
                    staging.join("archipelago"),
                    b"newer or interrupted component bytes",
                )
                .await
                .unwrap();
                if complete {
                    fs::write(
                        staging.join(STAGED_COMPLETE_MARKER),
                        serde_json::to_vec(&newer).unwrap(),
                    )
                    .await
                    .unwrap();
                }
                let (url, _, release, server) = d09_offer_server(&installed).await;
                save_mirrors(
                    dir.path(),
                    &[UpdateMirror {
                        url,
                        label: "isolated".into(),
                    }],
                )
                .await
                .unwrap();
                release.send(()).unwrap();
                assert!(check_for_updates(dir.path())
                    .await
                    .unwrap()
                    .available_update
                    .is_none());
                server.await.unwrap();
                let projected =
                    status_from_d09_disposition(dir.path(), Ok(d09_completed(&installed, "APPLY")))
                        .await
                        .unwrap();
                assert!(projected.update_in_progress);
                assert_eq!(
                    fs::read(staging.join("archipelago")).await.unwrap(),
                    b"newer or interrupted component bytes"
                );
                assert_eq!(has_staged_update(dir.path()).await, complete);
            }
        }
    }

    #[test]
    fn d09_selected_identity_matches_python_domain_and_rejects_duplicates() {
        let mut manifest = d09_manifest("B");
        let expected = format!("[\"B\",[[\"archipelago\",\"B\",\"{}\",1]]]", "e".repeat(64));
        assert_eq!(d09_release_identity(&manifest).unwrap(), expected);
        manifest.components[0].download_url = "https://another-mirror.invalid/backend".into();
        assert_eq!(d09_release_identity(&manifest).unwrap(), expected);
        manifest.components.push(manifest.components[0].clone());
        assert!(d09_release_identity(&manifest).is_err());
        manifest.components.pop();
        manifest.components[0].size_bytes = 0;
        assert!(d09_release_identity(&manifest).is_err());
    }

    #[tokio::test]
    async fn d09_completion_projects_apply_restore_and_lost_save_ack() {
        for action in ["APPLY", "RESTORE"] {
            let dir = tempfile::tempdir().unwrap();
            let manifest = d09_manifest("B");
            let status = d09_completed(&manifest, action);
            let mut state = UpdateState {
                available_update: Some(manifest.clone()),
                update_in_progress: true,
                ..UpdateState::default()
            };
            let staging = dir.path().join("update-staging");
            fs::create_dir(&staging).await.unwrap();
            fs::write(
                staging.join(STAGED_COMPLETE_MARKER),
                d09_marker(&manifest, &"a".repeat(32)),
            )
            .await
            .unwrap();
            fs::write(staging.join("archipelago"), b"evidence")
                .await
                .unwrap();
            let before = state.clone();
            reconcile_d09_completion(dir.path(), &mut state, &status)
                .await
                .unwrap();
            assert!(!state.update_in_progress);
            assert_eq!(state.rollback_available, action == "APPLY");
            assert!(state.available_update.is_none());
            assert!(!staging.exists());
            // Simulate a crash after rename but before saving native state.
            let mut restarted = before;
            reconcile_d09_completion(dir.path(), &mut restarted, &status)
                .await
                .unwrap();
            assert!(!restarted.update_in_progress);
            assert!(restarted.available_update.is_none());
            let restored = d09_completed(&manifest, "RESTORE");
            reconcile_d09_completion(dir.path(), &mut restarted, &restored)
                .await
                .unwrap();
            assert!(
                !restarted.rollback_available,
                "later restore projects even after staging was archived"
            );
        }
    }

    #[tokio::test]
    async fn d09_pending_unknown_missing_and_newer_generation_preserve_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = d09_manifest("B");
        let mut status = d09_completed(&manifest, "APPLY");
        let mut state = UpdateState {
            available_update: Some(manifest.clone()),
            update_in_progress: true,
            ..UpdateState::default()
        };
        let staging = dir.path().join("update-staging");
        fs::create_dir(&staging).await.unwrap();
        for phase in ["PENDING", "UNKNOWN", "NARROW_ACTIVATION_OBSERVED"] {
            status.state = phase.into();
            reconcile_d09_completion(dir.path(), &mut state, &status)
                .await
                .unwrap();
            assert!(state.update_in_progress); // even COMPLETE needs the matching marker
            assert!(state.available_update.is_some());
        }
        // A newer download of the SAME immutable bytes is a different attempt.
        let marker = d09_marker(&manifest, &"b".repeat(32));
        fs::write(staging.join(STAGED_COMPLETE_MARKER), &marker)
            .await
            .unwrap();
        reconcile_d09_completion(dir.path(), &mut state, &status)
            .await
            .unwrap();
        assert!(state.update_in_progress);
        assert!(staging.exists());
        let newer = d09_manifest("C");
        let marker = d09_marker(&newer, &"b".repeat(32));
        fs::write(staging.join(STAGED_COMPLETE_MARKER), &marker)
            .await
            .unwrap();
        reconcile_d09_completion(dir.path(), &mut state, &status)
            .await
            .unwrap();
        assert!(state.update_in_progress);
        state.available_update = Some(newer);
        reconcile_d09_completion(dir.path(), &mut state, &status)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(staging.join(STAGED_COMPLETE_MARKER))
                .await
                .unwrap(),
            marker
        );
        assert!(state.update_in_progress);
        assert_eq!(state.available_update.unwrap().version, "C");
    }

    /// apply_update takes the global single-flight UPDATE_OP_LOCK, so tests
    /// that call it must not run concurrently — one would see the other's
    /// lock and fail with "another update operation is already running".
    pub(super) static APPLY_TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn test_apply_refuses_unmarked_staging() {
        let _serial = APPLY_TEST_SERIAL.lock().await;
        // Regression: .198 v1.7.103 bricking — apply ran against a staging
        // dir that a concurrent download was still filling. Without the
        // .download-complete marker, apply must refuse before touching
        // anything.
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("update-staging");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::write(staging.join("archipelago"), b"partial")
            .await
            .unwrap();
        let err = apply_update(dir.path()).await.unwrap_err();
        assert!(
            err.to_string().contains("completion marker"),
            "got: {err:#}"
        );
    }

    #[tokio::test]
    async fn test_apply_refuses_staged_bytes_that_mismatch_manifest() {
        let _serial = APPLY_TEST_SERIAL.lock().await;
        // Marker present (a complete download once existed) but the staged
        // bytes no longer match the manifest — apply must re-verify and
        // refuse rather than install whatever is on disk.
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("update-staging");
        tokio::fs::create_dir_all(&staging).await.unwrap();
        tokio::fs::write(staging.join(STAGED_COMPLETE_MARKER), b"1")
            .await
            .unwrap();
        tokio::fs::write(staging.join("archipelago"), b"truncated-garbage")
            .await
            .unwrap();
        let mut state = UpdateState {
            available_update: Some(UpdateManifest {
                architecture: Some(std::env::consts::ARCH.into()),
                version: "999.0.0".to_string(),
                os_update: None,
                release_date: "2026-07-18".to_string(),
                changelog: vec![],
                components: vec![ComponentUpdate {
                    name: "archipelago".to_string(),
                    current_version: "1.0.0".to_string(),
                    new_version: "999.0.0".to_string(),
                    download_url: "http://example.invalid/archipelago".to_string(),
                    sha256: "0".repeat(64),
                    size_bytes: 49_949_048,
                    blake3: None,
                }],
            }),
            update_in_progress: true,
            ..UpdateState::default()
        };
        state.manifest_document = Some(sign_value(
            &test_release_key(),
            serde_json::to_value(state.available_update.as_ref().unwrap()).unwrap(),
        ));
        save_state(dir.path(), &state).await.unwrap();
        let err = apply_update(dir.path()).await.unwrap_err();
        assert!(
            err.to_string().contains("re-download before applying"),
            "got: {err:#}"
        );
        // Resilience: a refused apply must leave the update still available and
        // still staged, so the user can re-download and retry — never a wedge.
        let loaded = load_state(dir.path()).await.unwrap();
        assert!(
            loaded.available_update.is_some(),
            "a refused apply must not clear the available update"
        );
        assert!(
            loaded.update_in_progress,
            "a refused apply must leave the staged-update flag set for retry"
        );
    }

    #[tokio::test]
    async fn staged_validation_is_read_only_and_rejects_same_size_corruption() {
        use sha2::Digest;
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("update-staging");
        fs::create_dir_all(&staging).await.unwrap();
        fs::write(staging.join(STAGED_COMPLETE_MARKER), b"1")
            .await
            .unwrap();
        let elf = architecture::tests::elf(std::env::consts::ARCH);
        let bytes = elf.as_slice();
        fs::write(staging.join("archipelago"), bytes).await.unwrap();
        let mut state = UpdateState {
            // load_state would repair this version and erase the manifest.
            current_version: "old-fixture-version".into(),
            available_update: Some(UpdateManifest {
                architecture: Some(std::env::consts::ARCH.into()),
                version: "999.0.0".into(),
                os_update: None,
                release_date: "2026-10-26".into(),
                changelog: vec![],
                components: vec![ComponentUpdate {
                    name: "archipelago".into(),
                    current_version: "1.0.0".into(),
                    new_version: "999.0.0".into(),
                    download_url: "https://example.invalid/binary".into(),
                    sha256: hex::encode(sha2::Sha256::digest(bytes)),
                    size_bytes: bytes.len() as u64,
                    blake3: None,
                }],
            }),
            update_in_progress: true,
            ..UpdateState::default()
        };
        state.manifest_document = Some(sign_value(
            &test_release_key(),
            serde_json::to_value(state.available_update.as_ref().unwrap()).unwrap(),
        ));
        save_state(dir.path(), &state).await.unwrap();
        let before = fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap();
        assert_eq!(
            validate_staged_update(dir.path()).await.unwrap().version,
            "999.0.0"
        );
        let mut corrupt = bytes.to_vec();
        corrupt[0] ^= 1;
        fs::write(staging.join("archipelago"), &corrupt)
            .await
            .unwrap();
        let error = apply_update(dir.path()).await.unwrap_err();
        assert!(format!("{error:#}").contains("verification"), "{error:#}");
        assert_eq!(
            fs::read(dir.path().join(UPDATE_STATE_FILE)).await.unwrap(),
            before
        );
        assert_eq!(
            fs::read(staging.join("archipelago")).await.unwrap(),
            corrupt
        );
        assert!(!dir.path().join("update-backup").exists());
    }

    #[tokio::test]
    async fn test_dismiss_update_clears_available() {
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let state = UpdateState {
            available_update: Some(UpdateManifest {
                architecture: Some(std::env::consts::ARCH.into()),
                version: "2.0.0".to_string(),
                os_update: None,
                release_date: "2025-07-01".to_string(),
                changelog: vec![],
                components: vec![],
            }),
            ..UpdateState::default()
        };
        save_state(dir.path(), &state).await.unwrap();
        dismiss_update(dir.path()).await.unwrap();
        let loaded = load_state(dir.path()).await.unwrap();
        assert!(loaded.available_update.is_none());
    }

    #[tokio::test]
    async fn test_set_and_get_schedule() {
        let dir = tempfile::tempdir().unwrap();
        // Initialize state
        let _ = load_state(dir.path()).await.unwrap();

        set_schedule(dir.path(), UpdateSchedule::AutoApply)
            .await
            .unwrap();
        let schedule = get_schedule(dir.path()).await.unwrap();
        assert_eq!(schedule, UpdateSchedule::AutoApply);

        set_schedule(dir.path(), UpdateSchedule::Manual)
            .await
            .unwrap();
        let schedule = get_schedule(dir.path()).await.unwrap();
        assert_eq!(schedule, UpdateSchedule::Manual);
    }

    #[tokio::test]
    async fn test_get_status_returns_current_state() {
        let _serial = APPLY_TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let state = UpdateState {
            current_version: "3.0.0".to_string(),
            rollback_available: true,
            ..UpdateState::default()
        };
        save_state(dir.path(), &state).await.unwrap();
        let status = get_status(dir.path()).await.unwrap();
        // get_status → load_state, which rewrites current_version to
        // match the running binary (see the sideload-self-heal path).
        assert_eq!(status.current_version, env!("CARGO_PKG_VERSION"));
        assert!(status.rollback_available);
    }

    #[tokio::test]
    async fn test_pending_verification_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let marker = PendingVerification {
            applied_at: chrono::Utc::now().to_rfc3339(),
            new_version: "1.7.41-alpha".into(),
            previous_version: "1.7.40-alpha".into(),
            deadline_ts: chrono::Utc::now().timestamp() + 150,
        };
        write_pending_verification(dir.path(), &marker)
            .await
            .unwrap();
        let read = read_pending_verification(dir.path()).await.unwrap();
        assert_eq!(read.new_version, "1.7.41-alpha");
        assert_eq!(read.previous_version, "1.7.40-alpha");
        clear_pending_verification(dir.path()).await;
        assert!(read_pending_verification(dir.path()).await.is_none());
    }

    #[tokio::test]
    async fn test_pending_verification_absent_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_pending_verification(dir.path()).await.is_none());
    }

    #[tokio::test]
    async fn test_verify_pending_update_noop_without_marker() {
        let dir = tempfile::tempdir().unwrap();
        // No marker written -- must return quickly without doing anything
        // risky (network probes, rollback calls). We're just asserting
        // it doesn't panic or hang.
        verify_pending_update(dir.path()).await;
    }

    #[test]
    fn test_pending_verify_constants_are_sensible() {
        // Window must be generous enough for nginx + backend startup,
        // but less than the stale-marker threshold so a normal cycle
        // can complete without the marker being considered stale.
        assert!(PENDING_VERIFY_WINDOW_SECS < PENDING_VERIFY_MAX_AGE_SECS as u64);
        assert!(PENDING_VERIFY_WINDOW_SECS >= 60);
    }
}
