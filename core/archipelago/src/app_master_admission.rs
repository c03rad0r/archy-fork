//! Installed-owner master metadata and conditional, bounded private source cache.
//! A cache is not a registration, publication, payment or media authorization.
use crate::{
    identity::NodeIdentity,
    media_registration::{self as io, InstallationPin, Limits},
    native_rental_admission_client::AdmissionConfig,
};
use anyhow::{Context, Result};
use ed25519_dalek::Signer;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const DOMAIN: &str = "archipelago.indeehub.app-master-admission.v2";
const REQUEST: &str = "archipelago.indeehub.app-master.request.v2";
const RESPONSE: &str = "archipelago.indeehub.app-master.response.v2";
const MAX_BYTES: u64 = 16 * 1024 * 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Revision {
    pub configuration: String,
    pub authority: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Asset {
    pub project_id: String,
    pub backend_scope_id: String,
    pub content_id: String,
    pub file: String,
    pub revision: Revision,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Storage {
    pub version: u8,
    pub backend_scope_id: String,
    pub storage_profile_id: String,
    pub storage_generation: String,
    pub bucket: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Source {
    pub upload_identity: Option<String>,
    pub etag: String,
    pub size: u64,
    pub version_id: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CurrentVerification {
    pub kind: String,
    pub verification_id: String,
    pub confirmation_id: String,
    pub verified_at: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Binding {
    pub version: u8,
    pub app_audience: String,
    pub node_did: String,
    pub producer: String,
    pub owner_id: String,
    pub asset: Asset,
    pub storage: Storage,
    pub source: Source,
    pub upload_command_id: Option<String>,
    pub upload_receipt_id: Option<String>,
    pub file_digest: String,
    pub sha256: String,
    pub size_bytes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_verification: Option<CurrentVerification>,
}
impl Binding {
    pub(crate) fn canonical(&self) -> Result<String> {
        let a = &self.asset;
        let s = &self.storage;
        let o = &self.source;
        let mut values = serde_json::json!([
            if self.version == 3 {
                "archipelago.indeehub.app-master-admission.v3"
            } else {
                DOMAIN
            },
            self.version,
            self.app_audience,
            self.node_did,
            self.producer,
            self.owner_id,
            a.project_id,
            a.backend_scope_id,
            a.content_id,
            a.file,
            a.revision.configuration,
            a.revision.authority,
            s.version,
            s.backend_scope_id,
            s.storage_profile_id,
            s.storage_generation,
            s.bucket,
            o.upload_identity,
            o.etag,
            o.size,
            o.version_id,
            self.upload_command_id,
            self.upload_receipt_id,
            self.file_digest,
            self.sha256,
            self.size_bytes
        ]);
        if self.version == 3 {
            let p = self
                .current_verification
                .as_ref()
                .context("Current verification proof missing")?;
            values.as_array_mut().unwrap().push(serde_json::json!([
                p.kind,
                p.verification_id,
                p.confirmation_id,
                p.verified_at
            ]));
        }
        Ok(serde_json::to_string(&values)?)
    }
    pub(crate) fn hash(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(self.canonical()?.as_bytes())))
    }
    pub(crate) fn validate(&self, pin: &InstallationPin) -> Result<()> {
        anyhow::ensure!(
            matches!(self.version, 2 | 3)
                && self.app_audience == pin.app_audience
                && self.node_did == pin.node_did
                && self.storage.backend_scope_id == self.asset.backend_scope_id
                && self.source.size > 0
                && self.source.size <= MAX_BYTES
                && self.size_bytes == self.source.size.to_string()
                && hex64(&self.producer)
                && hex64(&self.sha256)
                && self
                    .file_digest
                    .strip_prefix("sha256-chunks-v1:")
                    .is_some_and(hex64),
            "Invalid master binding"
        );
        let mut ids = vec![
            &self.asset.backend_scope_id,
            &self.asset.revision.configuration,
            &self.asset.revision.authority,
        ];
        if self.version == 2 {
            anyhow::ensure!(
                self.storage.version == 1 && self.current_verification.is_none(),
                "Original upload proof changed"
            );
            ids.extend([
                &self.storage.storage_profile_id,
                &self.storage.storage_generation,
                self.upload_command_id
                    .as_ref()
                    .context("Original command missing")?,
                self.upload_receipt_id
                    .as_ref()
                    .context("Original receipt missing")?,
                self.source
                    .upload_identity
                    .as_ref()
                    .context("Original source missing")?,
            ]);
        } else {
            let p = self
                .current_verification
                .as_ref()
                .context("Current verification missing")?;
            anyhow::ensure!(
                self.storage.version == 2
                    && self.storage.storage_profile_id == "installed-private-s3-current-v1"
                    && hex64(&self.storage.storage_generation)
                    && self.upload_command_id.is_none()
                    && self.upload_receipt_id.is_none()
                    && self.source.upload_identity.is_none()
                    && p.kind == "owner-current-source-v1"
                    && p.verified_at <= 9_007_199_254_740_991,
                "Current proof must not claim original upload history"
            );
            ids.extend([&p.verification_id, &p.confirmation_id]);
        }
        for id in ids {
            let uuid = uuid::Uuid::parse_str(id)?;
            anyhow::ensure!(
                uuid.to_string() == *id && uuid.get_version_num() == 4,
                "Invalid master identity"
            );
        }
        anyhow::ensure!(
            self.asset
                .file
                .starts_with(&format!("projects/{}/file/", self.asset.project_id))
                && self.asset.file.len() <= 1024
                && !self.asset.file.chars().any(char::is_control)
                && !self.asset.file.contains('\\')
                && self
                    .asset
                    .file
                    .split('/')
                    .all(|p| !p.is_empty() && p != "." && p != "..")
                && !self.owner_id.is_empty(),
            "Invalid selected master"
        );
        Ok(())
    }
}
fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Request<'a> {
    version: u8,
    action: &'a str,
    issued_at: u64,
    nonce: String,
    owner_id: &'a str,
    producer: &'a str,
    asset: &'a Asset,
    binding_hash: Option<String>,
    signature: String,
    proof_versions: Vec<u8>,
}
pub(crate) fn request(
    identity: &NodeIdentity,
    pin: &InstallationPin,
    owner: &str,
    producer: &str,
    asset: &Asset,
    binding: Option<&Binding>,
    now: u64,
) -> Result<(Vec<u8>, String)> {
    let mut nonce = [0u8; 32];
    crate::entropy::draw_key_bytes(&mut rand::rngs::OsRng, &mut nonce)
        .context("app-master request nonce unavailable")?;
    let mut r = Request {
        version: 2,
        action: if binding.is_some() {
            "source"
        } else {
            "resolve"
        },
        issued_at: now,
        nonce: hex::encode(nonce),
        owner_id: owner,
        producer,
        asset,
        binding_hash: binding.map(Binding::hash).transpose()?,
        signature: String::new(),
        proof_versions: vec![2, 3],
    };
    let a = asset;
    let preimage = serde_json::to_string(&serde_json::json!([
        REQUEST,
        2,
        r.action,
        now,
        r.nonce,
        pin.app_audience,
        pin.node_did,
        owner,
        producer,
        a.project_id,
        a.backend_scope_id,
        a.content_id,
        a.file,
        a.revision.configuration,
        a.revision.authority,
        r.binding_hash,
        r.proof_versions
    ]))?;
    r.signature = hex::encode(identity.signing_key().sign(preimage.as_bytes()).to_bytes());
    let hash = hex::encode(Sha256::digest(serde_json::to_vec(&serde_json::json!([
        preimage,
        r.signature
    ]))?));
    Ok((serde_json::to_vec(&r)?, hash))
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Response {
    version: u8,
    request_hash: String,
    issued_at: u64,
    binding: Binding,
    signature: String,
}
fn verify_response(
    bytes: &[u8],
    key: &str,
    request_hash: &str,
    pin: &InstallationPin,
    owner: &str,
    producer: &str,
    asset: &Asset,
    now: u64,
) -> Result<Binding> {
    anyhow::ensure!(bytes.len() <= 16 * 1024, "Master response too large");
    let r: Response = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        r.version == 2
            && r.request_hash == request_hash
            && r.issued_at <= now.saturating_add(30)
            && now <= r.issued_at.saturating_add(60)
            && r.binding.owner_id == owner
            && r.binding.producer == producer
            && r.binding.asset == *asset,
        "Master response request/source changed"
    );
    r.binding.validate(pin)?;
    anyhow::ensure!(
        r.binding
            .current_verification
            .as_ref()
            .is_none_or(|p| p.verified_at <= r.issued_at),
        "Current proof is from the future"
    );
    let preimage = serde_json::to_vec(&serde_json::json!([
        RESPONSE,
        request_hash,
        r.issued_at,
        r.binding.canonical()?
    ]))?;
    anyhow::ensure!(
        NodeIdentity::verify(key, &preimage, &r.signature)?,
        "Master service signature failed"
    );
    Ok(r.binding)
}
pub(crate) async fn resolve(
    data: &Path,
    identity: &NodeIdentity,
    pin: &InstallationPin,
    owner: &str,
    producer: &str,
    asset: &Asset,
    now: u64,
    fast_review: bool,
) -> Result<Binding> {
    let config = AdmissionConfig::load_master(data, pin)?;
    let (request, hash) = request(identity, pin, owner, producer, asset, None, now)?;
    let mut response = config.master_request(false, &request, fast_review).await?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .context("Saved master verification did not finish. Retry this exact master; no registration was started.")?
    {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= 16 * 1024,
            "Master response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    let current = u64::try_from(chrono::Utc::now().timestamp())?;
    verify_response(
        &bytes,
        &config.service_public_key,
        &hash,
        pin,
        owner,
        producer,
        asset,
        current,
    )
}

/// Called only after explicit native preparation confirmation. The cache name
/// is native-generated from the authenticated binding, never the object key.
pub(crate) async fn cache_source(
    data: &Path,
    identity: &NodeIdentity,
    pin: &InstallationPin,
    binding: &Binding,
    now: u64,
    limits: &Limits<'_>,
) -> Result<PathBuf> {
    binding.validate(pin)?;
    anyhow::ensure!(
        binding.source.size <= limits.max_bytes,
        "Master exceeds preparation limit"
    );
    let config = AdmissionConfig::load_master(data, pin)?;
    let (request, _) = request(
        identity,
        pin,
        &binding.owner_id,
        &binding.producer,
        &binding.asset,
        Some(binding),
        now,
    )?;
    // Source endpoint independently revalidates DB and original verified bytes.
    let mut response = config.master_request(true, &request, false).await?;
    anyhow::ensure!(
        response.content_length() == Some(binding.source.size),
        "Master source length changed"
    );
    let root = io::open_directory(data)?;
    let cache = io::private_directory(&root, "app-master-cache")?;
    let name = binding.hash()?;
    let dir = io::private_directory(&cache, &name)?;
    io::lock_operation(&dir, limits, Instant::now() + Duration::from_secs(30))?;
    let extension = Path::new(&binding.asset.file)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    anyhow::ensure!(
        matches!(extension.as_str(), "mp4" | "m4v" | "webm" | "mov"),
        "Unsupported master format"
    );
    let filename = format!("source.{extension}");
    let path = data.join("app-master-cache").join(&name).join(&filename);
    if path.exists() {
        let mut file = io::open_at(&dir, &filename, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
        anyhow::ensure!(
            file.metadata()?.is_file() && file.metadata()?.mode() & 0o7777 == 0o400,
            "Master cache must remain immutable"
        );
        let (hash, size) = io::hash_file(&mut file, None, limits, &mut |_| Ok(()))?;
        anyhow::ensure!(
            hash == binding.sha256 && size == binding.source.size,
            "Protected master cache changed"
        );
        crate::snapshot_budget::finish_completed(
            data,
            &format!("app-master:{name}"),
            size,
            limits,
        )?;
        return Ok(path);
    }
    let reservation = crate::snapshot_budget::reserve(
        data,
        &format!("app-master:{name}"),
        binding.source.size,
        crate::snapshot_budget::DEFAULT_MAX_TOTAL_BYTES,
        crate::snapshot_budget::DEFAULT_MIN_FREE_BYTES,
        limits,
    )?;
    let (temporary, mut file) = io::temporary(&dir)?;
    let mut hash = Sha256::new();
    let mut size = 0u64;
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            !limits.cancelled.load(Ordering::Relaxed),
            "Preparation cancelled"
        );
        size = size
            .checked_add(chunk.len() as u64)
            .context("Master length overflow")?;
        anyhow::ensure!(size <= binding.source.size, "Master exceeds signed size");
        hash.update(&chunk);
        file.write_all(&chunk)?;
    }
    anyhow::ensure!(
        size == binding.source.size && hex::encode(hash.finalize()) == binding.sha256,
        "Master bytes changed"
    );
    file.set_permissions(std::fs::Permissions::from_mode(0o400))?;
    file.sync_all()?;
    io::publish_file(&dir, &temporary, &filename)?;
    dir.sync_all()?;
    reservation.finish(limits)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn binding() -> Binding {
        let id = "11111111-1111-4111-8111-111111111111".to_owned();
        Binding {
            version: 2,
            app_audience: "fixture".into(),
            node_did: "did:key:fixture".into(),
            producer: "aa".repeat(32),
            owner_id: "owner".into(),
            asset: Asset {
                project_id: "project".into(),
                backend_scope_id: id.clone(),
                content_id: "content".into(),
                file: "projects/project/file/film.mp4".into(),
                revision: Revision {
                    configuration: id.clone(),
                    authority: id.clone(),
                },
            },
            storage: Storage {
                version: 1,
                backend_scope_id: id.clone(),
                storage_profile_id: id.clone(),
                storage_generation: id.clone(),
                bucket: "private".into(),
            },
            source: Source {
                upload_identity: Some(id.clone()),
                etag: "\"original\"".into(),
                size: 4,
                version_id: None,
            },
            upload_command_id: Some(id.clone()),
            upload_receipt_id: Some(id),
            file_digest: format!("sha256-chunks-v1:{}", "bb".repeat(32)),
            sha256: "cc".repeat(32),
            size_bytes: "4".into(),
            current_verification: None,
        }
    }
    #[test]
    fn ordered_codec_separates_chunk_digest_and_exact_raw_bytes() {
        let b = binding();
        let array: serde_json::Value = serde_json::from_str(&b.canonical().unwrap()).unwrap();
        assert_eq!(array[23], b.file_digest);
        assert_eq!(array[24], b.sha256);
        assert_eq!(array[25], "4");
        for field in ["asset", "storage", "source", "revision", "receipt", "bytes"] {
            let mut changed = b.clone();
            match field {
                "asset" => changed.asset.content_id = "other".into(),
                "storage" => changed.storage.bucket = "other".into(),
                "source" => changed.source.etag = "\"other\"".into(),
                "revision" => changed.asset.revision.authority = "other".into(),
                "receipt" => changed.upload_receipt_id = Some("other".into()),
                _ => changed.sha256 = "dd".repeat(32),
            }
            assert_ne!(b.hash().unwrap(), changed.hash().unwrap());
        }
    }
    #[test]
    fn response_requires_private_pin_fresh_request_and_exact_selection() {
        let b = binding();
        let pin = InstallationPin {
            node_did: b.node_did.clone(),
            app_audience: b.app_audience.clone(),
        };
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let public = hex::encode(key.verifying_key().to_bytes());
        let request_hash = "dd".repeat(32);
        let preimage = serde_json::to_vec(&serde_json::json!([
            RESPONSE,
            request_hash,
            100,
            b.canonical().unwrap()
        ]))
        .unwrap();
        let r = Response {
            version: 2,
            request_hash: request_hash.clone(),
            issued_at: 100,
            binding: b.clone(),
            signature: hex::encode(key.sign(&preimage).to_bytes()),
        };
        let bytes = serde_json::to_vec(&r).unwrap();
        assert!(verify_response(
            &bytes,
            &public,
            &request_hash,
            &pin,
            &b.owner_id,
            &b.producer,
            &b.asset,
            100
        )
        .is_ok());
        assert!(verify_response(
            &bytes,
            &"ee".repeat(32),
            &request_hash,
            &pin,
            &b.owner_id,
            &b.producer,
            &b.asset,
            100
        )
        .is_err());
        assert!(verify_response(
            &bytes,
            &public,
            &"ff".repeat(32),
            &pin,
            &b.owner_id,
            &b.producer,
            &b.asset,
            100
        )
        .is_err());
        assert!(verify_response(
            &bytes,
            &public,
            &request_hash,
            &pin,
            &b.owner_id,
            &b.producer,
            &b.asset,
            161
        )
        .is_err());
        let mut changed = b.asset.clone();
        changed.content_id = "other".into();
        assert!(verify_response(
            &bytes,
            &public,
            &request_hash,
            &pin,
            &b.owner_id,
            &b.producer,
            &changed,
            100
        )
        .is_err());
    }
}
