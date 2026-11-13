//! Native staging of the exact authenticated encrypted master rendition into
//! immutable plaintext segments. Publisher AES keys never reach a buyer.
use super::film::{Manifest, Policy, Segment};
use crate::{
    app_master_admission::{self, Binding},
    identity::NodeIdentity,
    media_registration::{self as io, InstallationPin, Limits},
    native_rental_admission_client::AdmissionConfig,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SourceSegment {
    asset: String,
    duration_micros: u64,
    sha256: String,
    size: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Descriptor {
    version: u8,
    binding_sha256: String,
    render_sha256: String,
    source_sha256: String,
    duration_micros: u64,
    segments: Vec<SourceSegment>,
}
impl Descriptor {
    fn canonical(&self) -> Result<String> {
        Ok(serde_json::to_string(&json!([
            self.version,
            self.binding_sha256,
            self.render_sha256,
            self.source_sha256,
            self.duration_micros,
            self.segments
                .iter()
                .map(|s| json!([s.asset, s.duration_micros, s.sha256, s.size]))
                .collect::<Vec<_>>()
        ]))?)
    }
    fn manifest(&self, binding: &Binding, policy: Policy) -> Result<Manifest> {
        anyhow::ensure!(
            self.version == 1
                && self.binding_sha256 == binding.hash()?
                && self.source_sha256 == binding.sha256
                && self.render_sha256.len() == 64
                && self
                    .render_sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Original film rendition changed"
        );
        let mut duration = 0u64;
        for (index, s) in self.segments.iter().enumerate() {
            anyhow::ensure!(
                s.asset == format!("seg_{index:03}.ts"),
                "Original film segment order changed"
            );
            duration = duration
                .checked_add(s.duration_micros)
                .context("Film duration overflow")?;
        }
        anyhow::ensure!(
            duration == self.duration_micros,
            "Original film duration changed"
        );
        let manifest = Manifest {
            film_key: super::film::film_key(
                &binding.node_did,
                &binding.app_audience,
                &binding.producer,
                &binding.asset.project_id,
                &binding.sha256,
            )?,
            source_sha256: self.source_sha256.clone(),
            policy,
            segments: self
                .segments
                .iter()
                .map(|s| Segment {
                    sha256: s.sha256.clone(),
                    size: s.size,
                    duration_micros: s.duration_micros,
                })
                .collect(),
        };
        manifest.validate()?;
        Ok(manifest)
    }
}
#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "lowercase", deny_unknown_fields)]
enum Reply {
    #[serde(rename_all = "camelCase")]
    Preparing {
        completed_segments: u64,
        total_segments: u64,
    },
    #[serde(rename_all = "camelCase")]
    Ready {
        issued_at: u64,
        request_sha256: String,
        descriptor: Descriptor,
        signature: String,
    },
}
fn verified(
    reply: Reply,
    request_hash: &str,
    key: &str,
    binding: &Binding,
    policy: Policy,
    now: u64,
) -> Result<Option<(Descriptor, Manifest)>> {
    let Reply::Ready {
        issued_at,
        request_sha256,
        descriptor,
        signature,
    } = reply
    else {
        return Ok(None);
    };
    anyhow::ensure!(
        request_sha256 == request_hash
            && issued_at <= now.saturating_add(30)
            && now <= issued_at.saturating_add(60),
        "Stale film rendition proof"
    );
    let preimage = serde_json::to_vec(&json!([
        "archipelago.indeehub.metered-master.v1",
        request_hash,
        issued_at,
        descriptor.canonical()?
    ]))?;
    anyhow::ensure!(
        NodeIdentity::verify(key, &preimage, &signature)?,
        "Untrusted film rendition"
    );
    let manifest = descriptor.manifest(binding, policy)?;
    Ok(Some((descriptor, manifest)))
}
pub(crate) enum Preparation {
    Preparing {
        completed_segments: u64,
        total_segments: u64,
    },
    Ready {
        manifest: Manifest,
        directory: PathBuf,
    },
}
fn now() -> Result<u64> {
    Ok(u64::try_from(chrono::Utc::now().timestamp())?)
}
fn proof(
    identity: &NodeIdentity,
    pin: &InstallationPin,
    binding: &Binding,
) -> Result<(Vec<u8>, String)> {
    app_master_admission::request(
        identity,
        pin,
        &binding.owner_id,
        &binding.producer,
        &binding.asset,
        Some(binding),
        now()?,
    )
}
pub(crate) async fn prepare(
    data: &Path,
    identity: &NodeIdentity,
    pin: &InstallationPin,
    binding: &Binding,
    policy: Policy,
    limits: &Limits<'_>,
) -> Result<Preparation> {
    binding.validate(pin)?;
    policy.validate()?;
    anyhow::ensure!(
        identity.did_key()? == pin.node_did,
        "Wrong staging identity"
    );
    let config = AdmissionConfig::load_master(data, pin)?;
    let (request, request_hash) = proof(identity, pin, binding)?;
    let mut response = config.metered_master_request(false, &request).await?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= 16 * 1024 * 1024,
            "Film manifest too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    let reply: Reply = serde_json::from_slice(&bytes)?;
    if let Reply::Preparing {
        completed_segments,
        total_segments,
    } = reply
    {
        anyhow::ensure!(
            total_segments > 0 && total_segments <= 100_000 && completed_segments <= total_segments,
            "Invalid film preparation progress"
        );
        return Ok(Preparation::Preparing {
            completed_segments,
            total_segments,
        });
    }
    let (descriptor, manifest) = verified(
        reply,
        &request_hash,
        &config.service_public_key,
        binding,
        policy,
        now()?,
    )?
    .context("Original film rendition missing")?;
    let total = manifest.segments.iter().try_fold(0u64, |n, s| {
        n.checked_add(s.size).context("Film length overflow")
    })?;
    anyhow::ensure!(
        total <= limits.max_bytes,
        "Film rendition exceeds preparation limit"
    );
    let root = io::open_directory(data)?;
    let cache = io::private_directory(&root, "metered-film-cache")?;
    let directory = io::private_directory(&cache, &descriptor.render_sha256)?;
    io::lock_operation(&directory, limits, Instant::now() + Duration::from_secs(30))?;
    let budget_key = format!("metered-film:{}", descriptor.render_sha256);
    let reservation = crate::snapshot_budget::reserve(
        data,
        &budget_key,
        total,
        crate::snapshot_budget::DEFAULT_MAX_TOTAL_BYTES,
        crate::snapshot_budget::DEFAULT_MIN_FREE_BYTES,
        limits,
    )?;
    for segment in &descriptor.segments {
        anyhow::ensure!(
            !limits.cancelled.load(Ordering::Relaxed),
            "Film preparation cancelled"
        );
        match io::open_at(
            &directory,
            &segment.asset,
            libc::O_RDONLY | libc::O_NONBLOCK,
            0,
        ) {
            Ok(mut file) => {
                anyhow::ensure!(
                    file.metadata()?.is_file() && file.metadata()?.mode() & 0o7777 == 0o400,
                    "Film cache must remain immutable"
                );
                let (sha, size) = io::hash_file(&mut file, None, limits, &mut |_| Ok(()))?;
                anyhow::ensure!(
                    sha == segment.sha256 && size == segment.size,
                    "Original film segment changed"
                );
                continue;
            }
            Err(error) => {
                if !error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    return Err(error);
                }
            }
        }
        let (proof, _) = proof(identity, pin, binding)?;
        let request = serde_json::to_vec(
            &json!({"proof":serde_json::from_slice::<serde_json::Value>(&proof)?,"renderSha256":descriptor.render_sha256,"asset":segment.asset}),
        )?;
        let mut response = config.metered_master_request(true, &request).await?;
        anyhow::ensure!(
            response.content_length() == Some(segment.size),
            "Original film segment length changed"
        );
        let mut pending = super::film_pending::create(&directory)?;
        let mut hash = Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                !limits.cancelled.load(Ordering::Relaxed),
                "Film preparation cancelled"
            );
            size = size
                .checked_add(chunk.len() as u64)
                .context("Film segment overflow")?;
            anyhow::ensure!(size <= segment.size, "Film segment exceeds signed size");
            hash.update(&chunk);
            pending.file.write_all(&chunk)?;
        }
        anyhow::ensure!(
            size == segment.size && hex::encode(hash.finalize()) == segment.sha256,
            "Original film segment bytes changed"
        );
        pending
            .file
            .set_permissions(std::fs::Permissions::from_mode(0o400))?;
        pending.file.sync_all()?;
        io::publish_file(&directory, &pending.name, &segment.asset)?;
        directory.sync_all()?;
    }
    reservation.finish(limits)?;
    Ok(Preparation::Ready {
        manifest,
        directory: data
            .join("metered-film-cache")
            .join(&descriptor.render_sha256),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn metered_source_requires_pinned_fresh_exact_segment_proof() {
        let root = tempfile::tempdir().unwrap();
        let service = NodeIdentity::load_or_create(&root.path().join("service"))
            .await
            .unwrap();
        let id = "11111111-1111-4111-8111-111111111111";
        let binding:Binding=serde_json::from_value(json!({"version":2,"appAudience":"fixture","nodeDid":"did:key:fixture","ownerId":"owner","producer":"ab".repeat(32),
            "asset":{"projectId":"project","backendScopeId":id,"contentId":"content","file":"projects/project/file/source.mp4","revision":{"configuration":id,"authority":id}},
            "storage":{"version":1,"backendScopeId":id,"storageProfileId":id,"storageGeneration":id,"bucket":"private"},
            "source":{"uploadIdentity":id,"etag":"\"original\"","size":1024,"versionId":null},"uploadCommandId":id,"uploadReceiptId":id,"fileDigest":format!("sha256-chunks-v1:{}","cd".repeat(32)),"sha256":"ef".repeat(32),"sizeBytes":"1024"})).unwrap();
        let descriptor = Descriptor {
            version: 1,
            binding_sha256: binding.hash().unwrap(),
            render_sha256: "11".repeat(32),
            source_sha256: binding.sha256.clone(),
            duration_micros: 6_006_000,
            segments: vec![SourceSegment {
                asset: "seg_000.ts".into(),
                sha256: "22".repeat(32),
                size: 4096,
                duration_micros: 6_006_000,
            }],
        };
        let request_hash = "33".repeat(32);
        let policy = Policy {
            interval_micros: 60_000_000,
            price_sats: 10,
            ownership_cap_sats: Some(100),
        };
        let signature = service.sign(
            &serde_json::to_vec(&json!([
                "archipelago.indeehub.metered-master.v1",
                request_hash,
                1000,
                descriptor.canonical().unwrap()
            ]))
            .unwrap(),
        );
        let reply = |d: Descriptor| Reply::Ready {
            issued_at: 1000,
            request_sha256: request_hash.clone(),
            descriptor: d,
            signature: signature.clone(),
        };
        let accepted = verified(
            reply(descriptor.clone()),
            &request_hash,
            &service.pubkey_hex(),
            &binding,
            policy.clone(),
            1000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(accepted.1.segments[0].duration_micros, 6_006_000);
        assert!(verified(
            reply(descriptor.clone()),
            &request_hash,
            &service.pubkey_hex(),
            &binding,
            policy.clone(),
            1061
        )
        .is_err());
        assert!(verified(
            reply(descriptor.clone()),
            &"44".repeat(32),
            &service.pubkey_hex(),
            &binding,
            policy.clone(),
            1000
        )
        .is_err());
        let mut changed = descriptor.clone();
        changed.segments[0].sha256 = "55".repeat(32);
        assert!(verified(
            reply(changed),
            &request_hash,
            &service.pubkey_hex(),
            &binding,
            policy.clone(),
            1000
        )
        .is_err());
        let mut changed = descriptor;
        changed.segments[0].asset = "../key".into();
        assert!(changed.manifest(&binding, policy).is_err());
    }
}
