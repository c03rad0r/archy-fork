//! Remote app version catalog — DECOUPLES per-app updates from the binary OTA.
//!
//! Background: `image_versions.rs` reads the pinned image tags from
//! `image-versions.sh`, which is deployed *with the archipelago binary*. That
//! coupled every app update to a full node release. This module adds a remote
//! catalog (`app-catalog.json`) fetched over HTTP from the same origin as the
//! OTA manifest, refreshed periodically and on demand. Bumping an app's version
//! is then a JSON edit + push — no binary release.
//!
//! Resolution order (origin-always-wins, matching the DHT design's posture):
//!   1. Remote catalog (this module) — the live source of "available update".
//!   2. `image-versions.sh` pin — offline/baseline fallback when the catalog is
//!      missing or doesn't cover the app.
//!
//! ## Forward-compatibility with the DHT distribution plan
//! (`docs/dht-distribution-design.md`)
//! This catalog IS the "discovery / authenticity" layer of that plan. The schema
//! is deliberately extensible so the later phases bolt on WITHOUT a breaking
//! change:
//!   - `signature` / `signed_by` (top level) — Phase 0 seed-derived release-root
//!     signature over the canonical JSON. Required before use.
//!   - per-image `digest` / `size` — BLAKE3/SHA-256 content address + length, so
//!     the iroh swarm can fetch images by hash with the registry as origin.
//! Unknown fields are ignored (no `deny_unknown_fields`), so adding fields on the
//! publisher side never breaks older nodes.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;
use tracing::{debug, info, warn};

/// Filename for both the published catalog and the on-node cache.
#[cfg(not(target_arch = "aarch64"))]
// Keep a downgraded daemon from reading a migration-capable catalog from disk.
pub const APP_CATALOG_FILE: &str = "app-catalog-runtime-migration-v1.json";
#[cfg(target_arch = "aarch64")]
pub const APP_CATALOG_FILE: &str = "app-catalog-arm64.json";

/// Cache of the parsed catalog, invalidated when the cache file mtime changes.
static CACHE: Mutex<Option<CacheEntry>> = Mutex::new(None);

struct CacheEntry {
    path: PathBuf,
    mtime: SystemTime,
    catalog: AppCatalog,
}

/// Top-level catalog document.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppCatalog {
    /// Schema version. 1 = current. Bump only on incompatible changes.
    #[serde(default)]
    pub schema: u32,
    /// Publish date (RFC 3339 or YYYY-MM-DD). Informational.
    #[serde(default)]
    pub updated: String,
    /// app_id -> entry.
    #[serde(default)]
    pub apps: HashMap<String, AppCatalogEntry>,
    /// DHT-plan forward-compat: detached signature over the canonical JSON,
    /// produced by the seed-derived release-root key. Required before use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// DHT-plan forward-compat: publisher identity (did:key / npub).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
}

/// Per-app catalog entry.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppCatalogEntry {
    /// User-facing version string (drives the "Update available" badge text).
    pub version: String,
    /// Primary single-container image reference (`registry/repo:tag`). For stack
    /// apps this is the primary container's image (the one whose version the
    /// badge tracks — e.g. the IndeeHub frontend).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Stack apps only: container_name -> image reference. Components omitted here
    /// fall back to the `image-versions.sh` pin during an update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<HashMap<String, String>>,
    /// DHT-plan forward-compat: content address of the primary image (unused now).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// DHT-plan forward-compat: size in bytes of the primary image (unused now).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Optional human-readable changelog lines for this version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changelog: Vec<String>,
    /// Multi-version support (`docs/bitcoin-multi-version-design.md`): the bounded
    /// set of versions a user may install or switch to for this app. Empty for
    /// single-version apps; `version`/`image` above remain the default/latest for
    /// back-compat. Old nodes ignore this field (no `deny_unknown_fields`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<CatalogVersion>,
    /// Full app manifest, embedded so the app installs from the registry alone —
    /// no OTA-shipped `apps/<id>/manifest.yml`. Carried as the raw value the
    /// publisher signed (so it stays part of the verified preimage) and
    /// deserialized into an `AppManifest` by the orchestrator at load time, where
    /// it overrides the disk manifest (origin-wins). Absent during the migration
    /// window => the node falls back to the disk manifest. See
    /// `docs/registry-manifest-design.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<serde_json::Value>,
    /// Backward-compatible catalog rollout: old daemons ignore these and keep
    /// the base manifest. New daemons choose only variants they can safely apply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manifest_variants: Vec<CatalogManifestVariant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogManifestVariant {
    pub requires: Vec<String>,
    pub manifest: serde_json::Value,
}

fn selected_manifest(entry: AppCatalogEntry) -> Option<serde_json::Value> {
    // Never let an unknown future requirement become an unsafe partial match.
    for variant in entry.manifest_variants.into_iter().rev() {
        if !variant.requires.is_empty()
            && variant.requires.iter().all(|capability| {
                matches!(
                    capability.as_str(),
                    "runtime-migration-backup-v1" | "npm-legacy-host-gateway-v1"
                )
            })
        {
            return Some(variant.manifest);
        }
    }
    entry.manifest
}

/// One selectable version in an app's `versions[]` list. The catalog carries a
/// curated, bounded set (current + a few majors back); see
/// `docs/bitcoin-multi-version-design.md` §3 Phase 1.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct CatalogVersion {
    /// User-facing + tag-matching version string (e.g. `31.0`,
    /// `29.3.knots20260508`). Treated as the image tag.
    pub version: String,
    /// Concrete image reference for this version. When omitted the orchestrator
    /// falls back to composing `<default-repo>:<version>` from the entry image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Marks the default / latest version pre-selected in the install modal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    /// Deprecated versions are still installable but badged in the UI.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deprecated: bool,
    /// Optional end-of-life date (YYYY-MM-DD), surfaced in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eol: Option<String>,
}

/// Read-side cache file search order. Mirrors `image_versions.rs`: the running
/// daemon's data dir first (via env for dev), then the canonical runtime path.
fn cache_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(dir) = std::env::var("ARCHIPELAGO_DATA_DIR") {
        paths.push(Path::new(&dir).join(APP_CATALOG_FILE));
    }
    paths.push(Path::new("/var/lib/archipelago").join(APP_CATALOG_FILE));
    paths
}

fn find_cache_file() -> Option<(PathBuf, SystemTime)> {
    for p in cache_paths() {
        if let Ok(meta) = p.metadata() {
            if let Ok(mtime) = meta.modified() {
                return Some((p, mtime));
            }
        }
    }
    None
}

/// Load and cache the on-node catalog. Returns an empty catalog when absent —
/// callers then fall back to `image-versions.sh`.
fn load_global_catalog() -> AppCatalog {
    let (path, mtime) = match find_cache_file() {
        Some(v) => v,
        None => return AppCatalog::default(),
    };

    {
        let cache = CACHE.lock().unwrap();
        if let Some(ref entry) = *cache {
            if entry.path == path && entry.mtime == mtime {
                return entry.catalog.clone();
            }
        }
    }

    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            debug!("app-catalog: failed to read {}: {}", path.display(), e);
            return AppCatalog::default();
        }
    };
    let catalog: AppCatalog = match parse_verified_catalog(&content) {
        Ok(c) => c,
        Err(e) => {
            warn!("app-catalog: untrusted cache at {}: {}", path.display(), e);
            return AppCatalog::default();
        }
    };

    {
        let mut cache = CACHE.lock().unwrap();
        *cache = Some(CacheEntry {
            path,
            mtime,
            catalog: catalog.clone(),
        });
    }
    catalog
}

fn load_catalog() -> AppCatalog {
    let mut catalog = load_global_catalog();
    if let Some((path, _)) = find_cache_file() {
        if let Some(data_dir) = path.parent() {
            for (id, entry) in super::node_catalog::entries(data_dir) {
                catalog.apps.entry(id).or_insert(entry);
            }
        }
    }
    catalog
}

fn entry_for(app_id: &str) -> Option<AppCatalogEntry> {
    load_catalog().apps.get(app_id).cloned()
}

/// Return the cached catalog bytes only when they carry a signature anchored
/// to the release root. This is the browser App Store's source: newly signed
/// apps must appear without waiting for a frontend OTA, while unsigned or
/// self-signed registry data must never become an install button.
pub async fn verified_catalog_body(data_dir: &Path) -> anyhow::Result<String> {
    let path = data_dir.join(APP_CATALOG_FILE);
    let body = tokio::fs::read_to_string(&path)
        .await
        .with_context(|| format!("read signed app catalog {}", path.display()))?;
    parse_verified_catalog(&body)?;
    Ok(body)
}

/// Shared by remote, candidate, disk-cache and browser paths. Never accept a
/// self-consistent signature from a key outside the pinned release root.
fn parse_verified_catalog(body: &str) -> anyhow::Result<AppCatalog> {
    let raw: serde_json::Value = serde_json::from_str(body)?;
    anyhow::ensure!(
        matches!(
            crate::trust::verify_detached(&raw)?,
            crate::trust::SignatureStatus::Verified { anchored: true, .. }
        ),
        "app catalog is unsigned or its signer is not anchored to the release root"
    );
    validate_catalog_architecture(&raw, std::env::consts::ARCH)?;
    Ok(serde_json::from_value(raw)?)
}

/// The architecture is part of the authenticated catalog, including cache and
/// candidate reads. Historical unmarked catalogs authorize x86 nodes only.
pub(super) fn validate_catalog_architecture(
    raw: &serde_json::Value,
    target: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        matches!(target, "x86_64" | "aarch64"),
        "Unsupported catalog architecture"
    );
    let offered = match raw.get("architecture") {
        None => "x86_64",
        Some(serde_json::Value::String(value)) => value,
        Some(_) => anyhow::bail!("Invalid signed catalog architecture"),
    };
    anyhow::ensure!(
        offered == target,
        "Catalog architecture {offered} does not match this node ({target})"
    );
    Ok(())
}

/// Primary image for an app per the remote catalog, if covered.
pub fn catalog_primary_image(app_id: &str) -> Option<String> {
    entry_for(app_id).and_then(|e| e.image)
}

/// Resolve the same user-selected version for update preflight and completion
/// that the orchestrator uses when creating the replacement container.
pub fn catalog_update_target(app_id: &str) -> anyhow::Result<Option<String>> {
    update_target(
        app_id,
        entry_for(app_id),
        super::version_config::pinned_version(app_id).as_deref(),
        || super::image_versions::pinned_image_for_app(app_id),
    )
}

fn update_target(
    app_id: &str,
    entry: Option<AppCatalogEntry>,
    pin: Option<&str>,
    shipped_image: impl FnOnce() -> Option<String>,
) -> anyhow::Result<Option<String>> {
    let default = entry
        .as_ref()
        .and_then(|e| e.image.clone())
        .or_else(shipped_image);
    let Some(version) = pin else {
        return Ok(default);
    };
    let mut entry = entry.ok_or_else(|| anyhow::anyhow!("No catalog entry for pinned {app_id}"))?;
    let versions = std::mem::take(&mut entry.versions);
    let manifest_image = selected_manifest(entry)
        .and_then(|body| catalog_manifest_overlay(app_id, body))
        .and_then(|manifest| manifest.app.container.image)
        .or(default)
        .ok_or_else(|| {
            anyhow::anyhow!("No image repository for pinned {app_id} version {version}")
        })?;
    resolve_version_image(app_id, version, &manifest_image, versions)
        .map(Some)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Cannot resolve pinned {app_id} version {version} in the current catalog"
            )
        })
}

/// Find the declaration only in authenticated catalog manifests. Legacy
/// direct-pull paths must not invent a signing claim for hardcoded images.
pub async fn require_catalog_image_signature(image: &str) -> anyhow::Result<()> {
    require_catalog_image_proof(load_catalog(), image).await
}

async fn require_catalog_image_proof(catalog: AppCatalog, image: &str) -> anyhow::Result<()> {
    let claims = catalog_image_claims(catalog, image);
    if claims_authorize_digest(&claims) {
        return Ok(());
    }
    // A duplicate entry without a claim must never hide a real claim for the
    // same digest. Verify all distinct claims, independent of HashMap order.
    let real_claims: std::collections::BTreeSet<_> = claims
        .into_iter()
        .flatten()
        .filter(|claim| claim != "cosign://...")
        .collect();
    if real_claims.is_empty() {
        return archipelago_container::image_verify::enforce_signature_claim(image, None, false)
            .await;
    }
    for claim in real_claims {
        archipelago_container::image_verify::enforce_signature_claim(image, Some(&claim), false)
            .await?;
    }
    Ok(())
}

/// An immutable digest authorized by the pinned release root. A configured
/// mirror may change the repository only when its digest stays identical.
/// Every matching real claim retains its verification requirement.
pub fn release_signed_digest_image(image: &str) -> bool {
    catalog_authorizes_digest_image(load_catalog(), image)
}

fn claims_authorize_digest(claims: &[Option<String>]) -> bool {
    !claims.is_empty()
        && claims
            .iter()
            .all(|claim| matches!(claim.as_deref(), None | Some("cosign://...")))
}

fn catalog_authorizes_digest_image(catalog: AppCatalog, image: &str) -> bool {
    claims_authorize_digest(&catalog_image_claims(catalog, image))
}

fn catalog_image_claims(catalog: AppCatalog, image: &str) -> Vec<Option<String>> {
    if archipelago_container::image_verify::require_immutable_image(image).is_err() {
        return Vec::new();
    }
    let requested_digest = image.rsplit_once("@sha256:").unwrap().1;
    let same_digest = |declared: &str| {
        declared
            .rsplit_once("@sha256:")
            .is_some_and(|(_, digest)| digest == requested_digest)
    };
    catalog
        .apps
        .into_values()
        .filter_map(|entry| {
            let catalog_image = entry.image.as_deref().is_some_and(same_digest);
            let stack_image = entry
                .images
                .as_ref()
                .is_some_and(|images| images.values().any(|value| same_digest(value)));
            let version_image = entry
                .versions
                .iter()
                .any(|version| version.image.as_deref().is_some_and(same_digest));
            let manifest = selected_manifest(entry)?;
            let container = manifest.pointer("/app/container")?;
            let declared = container.get("image")?.as_str()?;
            if same_digest(declared) || catalog_image || stack_image || version_image {
                Some(match container.get("image_signature") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(serde_json::Value::String(claim)) => Some(claim.clone()),
                    // Invalid types must not silently become a missing claim.
                    Some(_) => Some(String::new()),
                })
            } else {
                None
            }
        })
        .collect()
}

/// Per-container stack image overrides from the catalog (container_name -> image).
pub fn catalog_stack_images(app_id: &str) -> HashMap<String, String> {
    entry_for(app_id).and_then(|e| e.images).unwrap_or_default()
}

/// All `(app_id, manifest-value)` pairs the registry catalog carries. The
/// orchestrator deserializes + validates each into an `AppManifest` and prefers
/// it over the disk manifest (origin-wins); disk remains the migration fallback.
/// Empty when the catalog is absent or no entry embeds a manifest.
pub fn catalog_manifest_values() -> Vec<(String, serde_json::Value)> {
    load_catalog()
        .apps
        .into_iter()
        .filter_map(|(id, e)| selected_manifest(e).map(|m| (id, m)))
        .collect()
}

/// A catalog-embedded manifest as the node actually applies it: parsed,
/// id-checked, validated, and image-only (build-source manifests defer to
/// disk). `None` = the caller must fall back to the disk manifest.
///
/// Shared between the orchestrator's load overlay and the app gate's port
/// classification so both answer "which manifest governs this app?" from the
/// same origin. They diverged once — the orchestrator published containers
/// from the catalog while the gate classified from stale disk manifests, and
/// the gate externally bound a port the catalog had declared `auth: local`
/// (nbxplorer 32838, a test node 2026-08-04).
pub fn catalog_manifest_overlay(
    app_id: &str,
    value: serde_json::Value,
) -> Option<archipelago_container::manifest::AppManifest> {
    let m: archipelago_container::manifest::AppManifest = match serde_json::from_value(value) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(app = %app_id, error = %e,
                "skipping unparseable catalog manifest; using disk fallback");
            return None;
        }
    };
    if m.app.id != app_id {
        tracing::warn!(catalog_id = %app_id, manifest_id = %m.app.id,
            "skipping catalog manifest: embedded app id mismatches catalog key");
        return None;
    }
    if let Err(e) = m.validate() {
        tracing::warn!(app = %app_id, error = %e,
            "skipping invalid catalog manifest; using disk fallback");
        return None;
    }
    if m.app.container.build.is_some() {
        tracing::debug!(app = %app_id,
            "catalog manifest has a build source; deferring to disk (phase 1 = image-only)");
        return None;
    }
    Some(m)
}

/// Like [`catalog_manifest_overlay`] but WITHOUT the build-source refusal —
/// for PORT CLASSIFICATION only, never for install/orchestration.
///
/// The on-node-built companion UIs (lnd-ui, bitcoin-ui, electrs-ui, fips-ui)
/// are exactly the apps whose port policy (auth/bind/session_passthrough)
/// must reach the gate reliably, yet their build sources made the overlay
/// defer to DISK manifests — whose only delivery paths (frontend runtime
/// payload, per-node repo copies) proved stale or absent across the fleet in
/// the v1.7.125 rollout: nodes served ungated UIs or 401-dead panels until
/// hand-fixed. The signed catalog is fresher and operator-signed; and the
/// gate's address binds fail safely on conflict with a container that
/// publishes differently (logged as CANNOT PROTECT), so classifying from the
/// catalog cannot open anything the running container hasn't already opened.
pub fn catalog_manifest_ports_overlay(
    app_id: &str,
    value: serde_json::Value,
) -> Option<archipelago_container::manifest::AppManifest> {
    let m: archipelago_container::manifest::AppManifest = serde_json::from_value(value).ok()?;
    if m.app.id != app_id {
        return None;
    }
    if m.validate().is_err() {
        return None;
    }
    Some(m)
}

/// The catalog's default/latest version string for an app (the top-level
/// `version` field), if covered. Used to decide whether an install-time
/// selection should pin (older) or track-latest (default).
pub fn catalog_default_version(app_id: &str) -> Option<String> {
    entry_for(app_id)
        .map(|e| e.version)
        .filter(|v| !v.is_empty())
}

/// Curated, selectable versions for an app per the remote catalog. Empty when
/// the catalog is absent or the app is single-version. The default entry (if
/// any) sorts first so callers can pre-select it.
pub fn catalog_versions(app_id: &str) -> Vec<CatalogVersion> {
    let mut versions = entry_for(app_id).map(|e| e.versions).unwrap_or_default();
    versions.sort_by_key(|v| !v.default); // default first, stable otherwise
    versions
}

/// Resolve the image for a specific selectable `version` of `app_id`, validated
/// same-repo against `manifest_image` (the same guard `catalog_image_override`
/// applies). The version's explicit `image` is used when present; otherwise the
/// repo of `manifest_image` is retagged with `version`. Returns `None` when the
/// version is unknown or would point at a different repository — the caller then
/// keeps the default resolution and the switch is refused upstream.
pub fn catalog_image_for_version(
    app_id: &str,
    version: &str,
    manifest_image: &str,
) -> Option<String> {
    resolve_version_image(app_id, version, manifest_image, catalog_versions(app_id))
}

fn resolve_version_image(
    app_id: &str,
    version: &str,
    manifest_image: &str,
    versions: Vec<CatalogVersion>,
) -> Option<String> {
    let entry = versions.into_iter().find(|v| v.version == version)?;
    let manifest_repo =
        crate::container::image_versions::image_without_registry_or_tag(manifest_image);
    let candidate = match entry.image {
        Some(img) => img,
        None => {
            // Retag the manifest's full registry/repo with the requested version.
            let repo = crate::container::image_versions::strip_tag(manifest_image);
            format!("{repo}:{version}")
        }
    };
    let same_repo = crate::container::image_versions::image_without_registry_or_tag(&candidate)
        == manifest_repo;
    if same_repo {
        Some(candidate)
    } else {
        warn!(
            "app-catalog: ignoring version {} for {} — repo mismatch (candidate={}, manifest={})",
            version, app_id, candidate, manifest_image
        );
        None
    }
}

/// Image override for the orchestrator's install/upgrade path. Returns the
/// catalog's primary image for `app_id` ONLY when it refers to the same
/// repository as the manifest's current image — a guard so a catalog typo can
/// never redirect an app to an unrelated image. `None` means "use the manifest
/// image as-is" (catalog absent, app uncovered, or repo mismatch).
pub fn catalog_image_override(app_id: &str, manifest_image: &str) -> Option<String> {
    let candidate = catalog_primary_image(app_id)?;
    let same_repo = crate::container::image_versions::image_without_registry_or_tag(&candidate)
        == crate::container::image_versions::image_without_registry_or_tag(manifest_image);
    if same_repo {
        Some(candidate)
    } else {
        warn!(
            "app-catalog: ignoring image for {} — repo mismatch (catalog={}, manifest={})",
            app_id, candidate, manifest_image
        );
        None
    }
}

/// Decoupled "available update" check for ALL apps.
///
/// Prefers the remote catalog; when the catalog covers the app, its verdict is
/// authoritative (so we never advertise a stale `image-versions.sh` pin over a
/// newer catalog, nor vice-versa). Falls back to the deployed pin only when the
/// catalog is missing or doesn't cover the app.
pub fn available_update_for_app(app_id: &str, running_image: &str) -> Option<String> {
    // A runner-pinned version is an explicit "stay here" choice — never advertise
    // an update over it (design §3 Phase 3). Auto-update, when enabled, ignores
    // the pin and is driven by the catalog tick, not this badge.
    if crate::container::version_config::pinned_version(app_id).is_some() {
        return None;
    }
    if let Some(catalog_image) = catalog_primary_image(app_id) {
        // Catalog covers this app with a concrete image -> authoritative.
        return crate::container::image_versions::available_catalog_update_for_images(
            &catalog_image,
            running_image,
        );
    }
    // Not covered by the catalog -> baseline pin from image-versions.sh.
    crate::container::image_versions::available_update_for_app(app_id, running_image)
}

/// Derive candidate catalog URLs from the OTA mirror list by swapping the
/// manifest filename for the catalog filename. Falls back to the default
/// manifest origin when no mirrors are configured.
fn catalog_urls_from_mirrors(mirrors: &[crate::update::UpdateMirror]) -> Vec<String> {
    catalog_urls_for_architecture(mirrors, std::env::consts::ARCH)
}

fn catalog_urls_for_architecture(
    mirrors: &[crate::update::UpdateMirror],
    target: &str,
) -> Vec<String> {
    let (manifest, catalog) = match target {
        "x86_64" => ("manifest.json", "runtime-migration-v1/app-catalog.json"),
        "aarch64" => ("manifest-arm64.json", "app-catalog-arm64.json"),
        _ => return Vec::new(),
    };
    let mut urls = Vec::new();
    for mirror in mirrors {
        if let Some(prefix) = mirror.url.strip_suffix(manifest) {
            // Replace the filename only, never text in an earlier path segment.
            if prefix.ends_with('/') {
                let url = format!("{prefix}{catalog}");
                if !urls.contains(&url) {
                    urls.push(url);
                }
            }
        }
    }
    urls
}

/// Outcome of [`refresh_catalog`]: the app count of the fetched catalog and
/// whether the cached bytes actually changed. `changed` drives the manifest-
/// overlay reload — catalog manifests only take effect once `load_manifests`
/// re-runs, and reloading on every unchanged hourly poll would be pure churn.
#[derive(Debug, Clone, Copy)]
pub struct CatalogRefresh {
    pub apps: usize,
    pub changed: bool,
}

/// Fetch the catalog from the first reachable mirror and atomically write it to
/// `<data_dir>/app-catalog.json`. Returns the app count and whether the cache
/// changed. Best-effort: a fetch failure leaves the existing cache untouched
/// (origin-always-wins; updates simply aren't refreshed this cycle).
pub async fn refresh_catalog(data_dir: &Path) -> anyhow::Result<CatalogRefresh> {
    // Explicit operator-only qualification of a signed candidate on selected
    // nodes. Never change fleet mirrors or fall back to an older public catalog
    // while a candidate is selected. Normal signature enforcement still applies.
    if let Some(path) = std::env::var_os("ARCHY_APP_CATALOG_CANDIDATE") {
        return refresh_candidate_catalog(data_dir, Path::new(&path)).await;
    }
    let mirrors = crate::update::load_mirrors(data_dir)
        .await
        .unwrap_or_default();
    let urls = catalog_urls_from_mirrors(&mirrors);
    if urls.is_empty() {
        debug!("app-catalog: no mirror-derived URLs to fetch from");
        return Ok(CatalogRefresh {
            apps: 0,
            changed: false,
        });
    }

    refresh_from_urls(data_dir, &urls).await
}

async fn refresh_from_urls(data_dir: &Path, urls: &[String]) -> anyhow::Result<CatalogRefresh> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()?;

    let mut last_err: Option<anyhow::Error> = None;
    for url in urls {
        match fetch_one(&client, url).await {
            Ok((catalog, body)) => {
                let count = catalog.apps.len();
                let changed = write_cache(data_dir, &body)?;
                if changed {
                    // Invalidate the in-process cache so the next read re-parses.
                    *CACHE.lock().unwrap() = None;
                }
                info!(
                    "app-catalog: refreshed from {} ({} apps{})",
                    url,
                    count,
                    if changed { ", changed" } else { ", unchanged" }
                );
                return Ok(CatalogRefresh {
                    apps: count,
                    changed,
                });
            }
            Err(e) => {
                debug!("app-catalog: fetch {} failed: {}", url, e);
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no catalog mirrors reachable")))
}

async fn refresh_candidate_catalog(data_dir: &Path, path: &Path) -> anyhow::Result<CatalogRefresh> {
    anyhow::ensure!(
        path.is_absolute(),
        "candidate catalog path must be absolute"
    );
    let metadata = tokio::fs::metadata(path)
        .await
        .context("inspect candidate catalog")?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() <= 4 * 1024 * 1024,
        "candidate catalog must be a file no larger than 4 MiB"
    );
    let body = tokio::fs::read_to_string(path)
        .await
        .context("read candidate catalog")?;
    anyhow::ensure!(
        body.len() <= 4 * 1024 * 1024,
        "candidate catalog exceeds 4 MiB"
    );
    let catalog = parse_verified_catalog(&body)?;
    let changed = write_cache(data_dir, &body)?;
    if changed {
        *CACHE.lock().unwrap() = None;
    }
    info!(
        apps = catalog.apps.len(),
        changed,
        "app-catalog: using explicitly selected signed candidate; public catalog refresh paused"
    );
    Ok(CatalogRefresh {
        apps: catalog.apps.len(),
        changed,
    })
}

async fn fetch_one(client: &reqwest::Client, url: &str) -> anyhow::Result<(AppCatalog, String)> {
    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status());
    }
    let body = resp.text().await?;
    let catalog = parse_verified_catalog(&body)?;

    Ok((catalog, body))
}

/// Atomically write the catalog cache. Caches the RAW fetched bytes — not a
/// re-serialization of the typed struct — for two reasons: the struct's
/// `apps` HashMap serializes in nondeterministic order (a re-serialized
/// comparison would report "changed" on every poll), and the raw bytes are
/// the signed preimage, so the cache stays signature-verifiable. Returns
/// `false` (skipping the write) when the bytes are identical to what's
/// already cached, so callers can tell a genuine catalog change from an
/// unchanged poll.
fn write_cache(data_dir: &Path, body: &str) -> anyhow::Result<bool> {
    let dest = data_dir.join(APP_CATALOG_FILE);
    if std::fs::read_to_string(&dest)
        .map(|current| current == body)
        .unwrap_or(false)
    {
        return Ok(false);
    }
    let tmp = data_dir.join(format!("{}.tmp", APP_CATALOG_FILE));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &dest)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_candidate(key_byte: u8) -> serde_json::Value {
        // Same test anchor as trust::signed_doc tests; never a production key.
        let anchor = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        std::env::set_var(
            "ARCHY_RELEASE_ROOT_PUBKEY",
            hex::encode(anchor.verifying_key().to_bytes()),
        );
        let key = ed25519_dalek::SigningKey::from_bytes(&[key_byte; 32]);
        let mut value = serde_json::json!({"schema":1,"architecture":std::env::consts::ARCH,"apps":{"demo":{"version":"2"}},"future_field":{"retain":true}});
        let (sig, did) = crate::trust::signed_doc::sign_detached(&key, &value).unwrap();
        value["signature"] = sig.into();
        value["signed_by"] = did.into();
        value
    }

    #[test]
    fn pinned_managed_update_uses_selected_digest_and_refuses_missing_pin() {
        let primary = format!("registry.test/lfg/bitcoin@sha256:{}", "a".repeat(64));
        let chosen = format!("registry.test/lfg/bitcoin@sha256:{}", "b".repeat(64));
        let entry = AppCatalogEntry {
            image: Some(primary.clone()),
            versions: vec![CatalogVersion {
                version: "31.0".into(),
                image: Some(chosen.clone()),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            update_target("bitcoin-core", Some(entry.clone()), None, || None).unwrap(),
            Some(primary)
        );
        assert_eq!(
            update_target("bitcoin-core", Some(entry.clone()), Some("31.0"), || None).unwrap(),
            Some(chosen)
        );
        assert!(update_target("bitcoin-core", Some(entry), Some("unknown"), || None).is_err());
    }

    #[test]
    fn pinned_managed_update_legacy_versions_preserve_registry_port() {
        let pinned = format!("registry.test:5443/lfg/bitcoin@sha256:{}", "a".repeat(64));
        let versions = vec![CatalogVersion {
            version: "31.0".into(),
            ..Default::default()
        }];
        assert_eq!(
            resolve_version_image("bitcoin-core", "31.0", &pinned, versions).as_deref(),
            Some("registry.test:5443/lfg/bitcoin:31.0")
        );
    }

    #[test]
    fn release_catalog_digest_proof_requires_matching_anchored_pin() {
        let digest = "a".repeat(64);
        let image = format!("registry.example/demo@sha256:{digest}");
        let mirror = format!("mirror.example/other@sha256:{digest}");
        let other = format!("registry.example/demo@sha256:{}", "b".repeat(64));
        let mut candidate = signed_candidate(7);
        candidate.as_object_mut().unwrap().remove("signature");
        candidate.as_object_mut().unwrap().remove("signed_by");
        candidate["apps"]["demo"]["manifest"] = serde_json::json!({
            "app": {"id": "demo", "container": {"image": image}}
        });
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let (signature, signer) =
            crate::trust::signed_doc::sign_detached(&key, &candidate).unwrap();
        candidate["signature"] = signature.into();
        candidate["signed_by"] = signer.into();
        let catalog = parse_verified_catalog(&candidate.to_string()).unwrap();
        assert!(catalog_authorizes_digest_image(catalog.clone(), &image));
        assert!(catalog_authorizes_digest_image(catalog.clone(), &mirror));
        assert!(!catalog_authorizes_digest_image(catalog.clone(), &other));
        assert!(!catalog_authorizes_digest_image(
            catalog,
            "registry.example/demo:latest"
        ));
        let mut tagged = parse_verified_catalog(&candidate.to_string()).unwrap();
        tagged
            .apps
            .get_mut("demo")
            .unwrap()
            .manifest
            .as_mut()
            .unwrap()["app"]["container"]["image"] =
            serde_json::json!("registry.example/demo:latest");
        assert!(!catalog_authorizes_digest_image(
            tagged,
            "registry.example/demo:latest"
        ));
        let mut cosign_claim = parse_verified_catalog(&candidate.to_string()).unwrap();
        cosign_claim
            .apps
            .get_mut("demo")
            .unwrap()
            .manifest
            .as_mut()
            .unwrap()["app"]["container"]["image_signature"] = serde_json::json!("cosign://signed");
        assert!(!catalog_authorizes_digest_image(cosign_claim, &image));
        candidate["apps"]["demo"]["manifest"]["app"]["container"]["image"] =
            serde_json::json!(other);
        assert!(parse_verified_catalog(&candidate.to_string()).is_err());
    }

    #[tokio::test]
    async fn duplicate_digest_cannot_hide_a_required_signature() {
        let image = format!("registry.example/demo@sha256:{}", "a".repeat(64));
        let other = format!("registry.example/other@sha256:{}", "b".repeat(64));
        for field in ["manifest", "primary", "stack", "version"] {
            let mut signed_entry = serde_json::json!({"version":"1", "manifest":{"app":{
                "id":"signed", "container":{"image":other, "image_signature":"cosign://signed"}}}});
            match field {
                "manifest" => {
                    signed_entry["manifest"]["app"]["container"]["image"] = image.clone().into()
                }
                "primary" => signed_entry["image"] = image.clone().into(),
                "stack" => signed_entry["images"] = serde_json::json!({"worker":image}),
                _ => signed_entry["versions"] = serde_json::json!([{"version":"1","image":image}]),
            }
            let catalog: AppCatalog = serde_json::from_value(serde_json::json!({"apps":{
                "unsigned-claim":{"version":"1","manifest":{"app":{"id":"unsigned-claim",
                    "container":{"image":image}}}}, "signed":signed_entry
            }}))
            .unwrap();
            assert!(
                !catalog_authorizes_digest_image(catalog.clone(), &image),
                "{field}"
            );
            let claims = catalog_image_claims(catalog, &image);
            assert!(claims.contains(&Some("cosign://signed".into())), "{field}");
            // Missing claims cannot erase an invalid explicit claim either.
            // An empty declared claim fails without invoking external cosign.
            let mut malformed: AppCatalog = serde_json::from_value(serde_json::json!({"apps":{
                "a":{"version":"1","manifest":{"app":{"container":{"image":image}}}},
                "b":{"version":"1","manifest":{"app":{"container":{"image":image,"image_signature":""}}}}
            }})).unwrap();
            assert!(require_catalog_image_proof(malformed.clone(), &image)
                .await
                .is_err());
            malformed
                .apps
                .get_mut("b")
                .unwrap()
                .manifest
                .as_mut()
                .unwrap()["app"]["container"]["image_signature"] = "cosign://...".into();
            assert!(require_catalog_image_proof(malformed, &image).await.is_ok());
        }
    }

    async fn catalog_fixture_server(body: String) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/app-catalog.json", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
                assert!(request.len() < 16384);
            }
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
        });
        (url, task)
    }

    #[tokio::test]
    async fn catalog_mirrors_fail_closed_and_preserve_verified_cache() {
        let dir = tempfile::tempdir().unwrap();
        let good = signed_candidate(7).to_string();
        let (url, server) = catalog_fixture_server(good.clone()).await;
        assert_eq!(refresh_from_urls(dir.path(), &[url]).await.unwrap().apps, 1);
        server.await.unwrap();
        assert_eq!(verified_catalog_body(dir.path()).await.unwrap(), good);
        let mut stripped = signed_candidate(7);
        stripped.as_object_mut().unwrap().remove("signature");
        let mut tampered = signed_candidate(7);
        tampered["future_field"]["retain"] = false.into();
        for bad in [
            r#"{"schema":1,"apps":{}}"#.to_owned(),
            stripped.to_string(),
            tampered.to_string(),
            signed_candidate(11).to_string(),
        ] {
            let (url, server) = catalog_fixture_server(bad.clone()).await;
            assert!(refresh_from_urls(dir.path(), &[url]).await.is_err());
            server.await.unwrap();
            assert_eq!(verified_catalog_body(dir.path()).await.unwrap(), good);
            assert!(
                parse_verified_catalog(&bad).is_err(),
                "disk read and remote fetch share the gate"
            );
        }
    }

    #[tokio::test]
    async fn candidate_catalog_preserves_signed_bytes_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("candidate.json");
        let body = serde_json::to_string_pretty(&signed_candidate(7)).unwrap();
        std::fs::write(&path, &body).unwrap();
        let first = refresh_candidate_catalog(dir.path(), &path).await.unwrap();
        assert!(first.changed);
        assert_eq!(first.apps, 1);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(APP_CATALOG_FILE)).unwrap(),
            body
        );
        assert!(
            !refresh_candidate_catalog(dir.path(), &path)
                .await
                .unwrap()
                .changed
        );
    }

    #[tokio::test]
    async fn rejected_candidate_never_replaces_previous_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("candidate.json");
        let previous = "previous cached bytes";
        write_cache(dir.path(), previous).unwrap();
        let mut tampered = signed_candidate(7);
        tampered["apps"]["demo"]["version"] = "tampered".into();
        for body in [
            "malformed".into(),
            r#"{"schema":1,"apps":{}}"#.into(),
            signed_candidate(11).to_string(),
            tampered.to_string(),
            " ".repeat(4 * 1024 * 1024 + 1),
        ] {
            std::fs::write(&path, body).unwrap();
            assert!(refresh_candidate_catalog(dir.path(), &path).await.is_err());
            assert_eq!(
                std::fs::read_to_string(dir.path().join(APP_CATALOG_FILE)).unwrap(),
                previous
            );
        }
        std::fs::remove_file(&path).unwrap();
        assert!(refresh_candidate_catalog(dir.path(), &path).await.is_err());
        assert!(
            refresh_candidate_catalog(dir.path(), Path::new("relative.json"))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(APP_CATALOG_FILE)).unwrap(),
            previous
        );
    }

    #[test]
    fn catalog_migration_variant_is_compatible_with_old_and_future_daemons() {
        let raw = serde_json::json!({
            "version": "2.45.0", "manifest": {"app": {"id": "portainer", "container": {}}},
            "manifest_variants": [{"requires": ["runtime-migration-backup-v1"],
                "manifest": {"app": {"id": "portainer", "container": {"network": "slirp4netns"}, "backup_before_runtime_change": true}}}]
        });
        #[derive(Deserialize)]
        struct OldEntry {
            manifest: serde_json::Value,
        }
        let old: OldEntry = serde_json::from_value(raw.clone()).unwrap();
        assert!(old.manifest["app"]["container"].get("network").is_none());
        let current: AppCatalogEntry = serde_json::from_value(raw.clone()).unwrap();
        let chosen = selected_manifest(current).unwrap();
        assert_eq!(chosen["app"]["container"]["network"], "slirp4netns");
        assert_eq!(chosen["app"]["backup_before_runtime_change"], true);
        let mut future = raw;
        future["manifest_variants"][0]["requires"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("unknown-next-capability"));
        let chosen = selected_manifest(serde_json::from_value(future).unwrap()).unwrap();
        assert!(chosen["app"]["container"].get("network").is_none());
    }

    #[test]
    fn new_app_requires_supported_variant_without_legacy_fallback() {
        let mut raw = serde_json::json!({
            "version": "6.1.9",
            "manifest_variants": [{"requires": ["runtime-migration-backup-v1"],
                "manifest": {"app": {"id": "qortal", "backup_before_runtime_change": true}}}]
        });
        #[derive(Deserialize)]
        struct OldEntry {
            manifest: Option<serde_json::Value>,
            image: Option<String>,
        }
        let old: OldEntry = serde_json::from_value(raw.clone()).unwrap();
        assert!(old.manifest.is_none() && old.image.is_none());
        let current = selected_manifest(serde_json::from_value(raw.clone()).unwrap()).unwrap();
        assert_eq!(current["app"]["backup_before_runtime_change"], true);
        raw["manifest_variants"][0]["requires"][0] = serde_json::json!("unsupported-backup-v2");
        assert!(selected_manifest(serde_json::from_value(raw).unwrap()).is_none());
    }

    #[test]
    fn npm_gateway_variant_requires_explicit_runtime_support() {
        let mut raw = serde_json::json!({
            "version": "2.12.1", "manifest": {"network":"pasta"},
            "manifest_variants": [{"requires":["runtime-migration-backup-v1", "npm-legacy-host-gateway-v1"],
                "manifest":{"network":"slirp4netns:allow_host_loopback=true,cidr=169.254.1.0/24"}}]
        });
        assert_eq!(
            selected_manifest(serde_json::from_value(raw.clone()).unwrap()).unwrap()["network"],
            "slirp4netns:allow_host_loopback=true,cidr=169.254.1.0/24"
        );
        // A runtime missing any required capability must retain the base.
        raw["manifest_variants"][0]["requires"][1] = serde_json::json!("unknown-gateway-v2");
        assert_eq!(
            selected_manifest(serde_json::from_value(raw).unwrap()).unwrap()["network"],
            "pasta"
        );
    }

    #[test]
    fn parses_and_ignores_unknown_fields() {
        let json = r#"{
            "schema": 1,
            "updated": "2026-06-16",
            "future_field": "ignored",
            "signature": "sig123",
            "signed_by": "did:key:zABC",
            "apps": {
                "indeedhub": {
                    "version": "1.0.1",
                    "image": "source.archipelago-foundation.org/lfg2025/indeedhub:1.0.1",
                    "digest": "blake3:deadbeef",
                    "size": 12345,
                    "another_future_field": true
                }
            }
        }"#;
        let cat: AppCatalog = serde_json::from_str(json).unwrap();
        assert_eq!(cat.schema, 1);
        assert_eq!(cat.signature.as_deref(), Some("sig123"));
        let e = cat.apps.get("indeedhub").unwrap();
        assert_eq!(e.version, "1.0.1");
        assert_eq!(
            e.image.as_deref(),
            Some("source.archipelago-foundation.org/lfg2025/indeedhub:1.0.1")
        );
        assert_eq!(e.digest.as_deref(), Some("blake3:deadbeef"));
    }

    #[test]
    fn write_cache_reports_changed_only_on_new_bytes() {
        // The changed flag gates the runtime manifest-overlay reload: an
        // unchanged hourly poll must NOT report changed (or every tick would
        // rebuild the manifest map), while a genuinely new catalog must. Raw
        // fetched bytes are compared — a re-serialized comparison would flap
        // on the apps HashMap's nondeterministic key order (seen live on .228).
        let dir = tempfile::tempdir().unwrap();
        let body = r#"{"schema":1,"apps":{"demo":{"version":"1.0.0"}}}"#;
        assert!(
            write_cache(dir.path(), body).unwrap(),
            "first write is a change"
        );
        assert!(
            !write_cache(dir.path(), body).unwrap(),
            "identical rewrite is not a change"
        );
        let body2 = r#"{"schema":1,"apps":{"demo":{"version":"1.0.1"}}}"#;
        assert!(
            write_cache(dir.path(), body2).unwrap(),
            "new catalog bytes are a change"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(APP_CATALOG_FILE)).unwrap(),
            body2,
            "cache holds the raw signed preimage bytes"
        );
    }

    #[test]
    fn entry_carries_embedded_manifest() {
        let json = r#"{
            "schema": 1,
            "apps": {
                "demo": {
                    "version": "1.0.0",
                    "manifest": {
                        "app": {
                            "id": "demo",
                            "name": "Demo",
                            "version": "1.0.0",
                            "container": { "image": "registry/demo:1.0.0" }
                        }
                    }
                }
            }
        }"#;
        let cat: AppCatalog = serde_json::from_str(json).unwrap();
        let e = cat.apps.get("demo").unwrap();
        let m = e.manifest.as_ref().expect("manifest present");
        assert_eq!(m["app"]["id"], "demo");
    }

    #[test]
    fn empty_catalog_when_absent_is_default() {
        let cat = AppCatalog::default();
        assert!(cat.apps.is_empty());
        assert!(cat.signature.is_none());
    }

    #[test]
    fn catalog_url_derived_from_mirror() {
        let mirrors = vec![crate::update::UpdateMirror {
            url: "https://source.archipelago-foundation.org/lfg2025/archy/raw/branch/main/releases/manifest.json"
                .to_string(),
            label: "Server 1".to_string(),
        }];
        let urls = catalog_urls_for_architecture(&mirrors, "x86_64");
        assert_eq!(
            urls,
            vec![
                "https://source.archipelago-foundation.org/lfg2025/archy/raw/branch/main/releases/runtime-migration-v1/app-catalog.json"
                    .to_string()
            ]
        );
    }

    #[test]
    fn arm_catalog_never_falls_back_to_x86_mirror_or_cache_authority() {
        let mirrors = [
            "https://example.test/releases/manifest.json",
            "https://example.test/releases/manifest-arm64.json",
            "https://example.test/releases/manifest-arm64.json",
            "https://example.test/manifest.json/archive/manifest-arm64.json",
            "https://example.test/releases/not-manifest-arm64.json",
        ]
        .map(|url| crate::update::UpdateMirror {
            url: url.into(),
            label: "fixture".into(),
        });
        assert_eq!(
            catalog_urls_for_architecture(&mirrors, "aarch64"),
            vec![
                "https://example.test/releases/app-catalog-arm64.json",
                "https://example.test/manifest.json/archive/app-catalog-arm64.json"
            ]
        );
        assert!(catalog_urls_for_architecture(&mirrors, "riscv64").is_empty());
        assert!(validate_catalog_architecture(&serde_json::json!({}), "x86_64").is_ok());
        assert!(validate_catalog_architecture(&serde_json::json!({}), "aarch64").is_err());
        for offered in [
            serde_json::json!("aarch64"),
            serde_json::json!("x86_64"),
            serde_json::Value::Null,
            serde_json::json!("arm64"),
        ] {
            let raw = serde_json::json!({"architecture":offered});
            for target in ["x86_64", "aarch64"] {
                assert_eq!(
                    validate_catalog_architecture(&raw, target).is_ok(),
                    raw["architecture"] == target
                );
            }
        }
    }

    #[tokio::test]
    async fn correctly_signed_cross_arch_catalog_is_rejected_by_candidate_and_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut raw = signed_candidate(7);
        raw.as_object_mut().unwrap().remove("signature");
        raw.as_object_mut().unwrap().remove("signed_by");
        raw["architecture"] = if std::env::consts::ARCH == "aarch64" {
            "x86_64"
        } else {
            "aarch64"
        }
        .into();
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let (sig, did) = crate::trust::signed_doc::sign_detached(&key, &raw).unwrap();
        raw["signature"] = sig.into();
        raw["signed_by"] = did.into();
        let body = raw.to_string();
        assert!(parse_verified_catalog(&body)
            .unwrap_err()
            .to_string()
            .contains("architecture"));
        let candidate = dir.path().join("candidate.json");
        std::fs::write(&candidate, &body).unwrap();
        assert!(refresh_candidate_catalog(dir.path(), &candidate)
            .await
            .is_err());
        std::fs::write(dir.path().join(APP_CATALOG_FILE), &body).unwrap();
        assert!(verified_catalog_body(dir.path()).await.is_err());
        let (url, server) = catalog_fixture_server(body).await;
        assert!(refresh_from_urls(dir.path(), &[url]).await.is_err());
        server.await.unwrap();
    }

    // The signed-catalog body served to the browser must be the anchored,
    // release-root-verified bytes — and nothing else. Unsigned caches (the
    // migration-window form) and self-consistent-but-unanchored signatures
    // must both be refused so a tampered mirror can never become an install
    // button (same posture as the OTA manifest supply-chain gate).
    #[tokio::test]
    async fn verified_catalog_body_rejects_unsigned_cache() {
        let dir = tempfile::tempdir().unwrap();
        write_cache(
            dir.path(),
            r#"{"schema":1,"apps":{"demo":{"version":"1"}}}"#,
        )
        .unwrap();
        let err = verified_catalog_body(dir.path()).await.unwrap_err();
        assert!(err.to_string().contains("unsigned"));
    }

    #[tokio::test]
    async fn verified_catalog_body_rejects_missing_cache() {
        let dir = tempfile::tempdir().unwrap();
        assert!(verified_catalog_body(dir.path()).await.is_err());
    }
}
