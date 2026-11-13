//! Producer-approved native metered publication receipt. Preparing a rendition
//! alone never advertises it or starts a viewer payment.
use super::{
    film::{Manifest, Policy},
    film_source::{self, Preparation},
};
use crate::{
    app_master_admission::Binding,
    identity::NodeIdentity,
    media_registration::{self as io, InstallationPin, Limits},
};
use anyhow::{Context, Result};
use nostr_sdk::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};
const DOMAIN: &str = "archipelago.indeehub.metered-registration.v1";
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Receipt {
    pub version: u8,
    pub app_audience: String,
    pub node_did: String,
    pub producer: String,
    pub project_id: String,
    pub content_id: String,
    pub manifest_sha256: String,
    pub source_sha256: String,
    pub size_bytes: String,
    pub duration_micros: u64,
    pub interval_micros: u64,
    pub price_sats: u64,
    pub ownership_cap_sats: Option<u64>,
    pub issued_at: u64,
    pub signature: String,
}
impl Receipt {
    pub fn preimage(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&json!([
            DOMAIN,
            self.version,
            self.app_audience,
            self.node_did,
            self.producer,
            self.project_id,
            self.content_id,
            self.manifest_sha256,
            self.source_sha256,
            self.size_bytes,
            self.duration_micros,
            self.interval_micros,
            self.price_sats,
            self.ownership_cap_sats,
            self.issued_at
        ]))?)
    }
    pub fn validate(&self, identity: &NodeIdentity, manifest: &Manifest) -> Result<()> {
        self.verify(&identity.did_key()?, manifest)
    }
    pub fn verify(&self, expected_seller: &str, manifest: &Manifest) -> Result<()> {
        let public_key = hex::encode(crate::identity::pubkey_bytes_from_did_key(expected_seller)?);
        let hash = manifest.commitment()?;
        let size = manifest.segments.iter().try_fold(0u64, |n, s| {
            n.checked_add(s.size).context("Film size overflow")
        })?;
        let duration = manifest.segments.iter().try_fold(0u64, |n, s| {
            n.checked_add(s.duration_micros)
                .context("Film duration overflow")
        })?;
        anyhow::ensure!(
            self.version == 1
                && self.node_did == expected_seller
                && self.content_id == format!("metered_{hash}")
                && self.manifest_sha256 == hash
                && manifest.film_key
                    == super::film::film_key(
                        &self.node_did,
                        &self.app_audience,
                        &self.producer,
                        &self.project_id,
                        &self.source_sha256
                    )?
                && self.source_sha256 == manifest.source_sha256
                && self.size_bytes == size.to_string()
                && self.duration_micros == duration
                && self.interval_micros == manifest.policy.interval_micros
                && self.price_sats == manifest.policy.price_sats
                && self.ownership_cap_sats == manifest.policy.ownership_cap_sats
                && NodeIdentity::verify(&public_key, &self.preimage()?, &self.signature)?,
            "Original metered registration changed"
        );
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stored {
    pub receipt: Receipt,
    pub manifest: Manifest,
    pub render_sha256: String,
}
pub(crate) fn approval(binding: &Binding, policy: &Policy) -> Result<Value> {
    policy.validate()?;
    Ok(
        json!({"domain":"archipelago.media-stream.approval.v1","action":"Prepare this exact film and metered rate","binding":binding,"policy":policy}),
    )
}
fn verify_approval(binding: &Binding, policy: &Policy, event: &Event, now: u64) -> Result<()> {
    event.verify()?;
    anyhow::ensure!(
        event.kind.as_u16() == 27241
            && event.pubkey.to_hex() == binding.producer
            && event.created_at.as_secs() <= now.saturating_add(30)
            && now <= event.created_at.as_secs().saturating_add(300),
        "Metered producer approval changed"
    );
    let encoded = serde_json::to_value(event)?;
    anyhow::ensure!(
        encoded["tags"] == json!([["d", "archipelago.media-stream.approval.v1"]])
            && serde_json::from_str::<Value>(&event.content)? == approval(binding, policy)?,
        "Metered source or price approval changed"
    );
    Ok(())
}
pub(crate) enum ResultState {
    Preparing {
        completed_segments: u64,
        total_segments: u64,
    },
    Ready(Receipt),
}
// A publication command may advance the project's edit revision after the
// first signed registration. That changes the staging render key, which binds
// the revision, even when every delivered segment and metered term is identical.
// Keep the original signed receipt and its immutable cached rendition in that
// case. A different manifest or identity must still create a distinct film.
fn existing_receipt(
    stored: &Stored,
    manifest: &Manifest,
    identity: &NodeIdentity,
    producer: &str,
    project_id: &str,
    app_audience: &str,
) -> Result<Receipt> {
    stored.receipt.validate(identity, &stored.manifest)?;
    anyhow::ensure!(
        stored.render_sha256.len() == 64
            && stored
                .render_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && stored.manifest == *manifest
            && stored.receipt.producer == producer
            && stored.receipt.project_id == project_id
            && stored.receipt.app_audience == app_audience,
        "Original film registration changed"
    );
    Ok(stored.receipt.clone())
}
pub(crate) async fn prepare(
    data: &Path,
    identity: &NodeIdentity,
    pin: &InstallationPin,
    binding: &Binding,
    policy: Policy,
    event: &Event,
    limits: &Limits<'_>,
) -> Result<ResultState> {
    let now = u64::try_from(chrono::Utc::now().timestamp())?;
    binding.validate(pin)?;
    verify_approval(binding, &policy, event, now)?;
    let (manifest, path) =
        match if data.join("native-metered-render.enabled").is_file() { super::film_render::prepare(data, identity, pin, binding, policy, limits).await? } else { film_source::prepare(data, identity, pin, binding, policy, limits).await? } {
            Preparation::Preparing {
                completed_segments,
                total_segments,
            } => {
                return Ok(ResultState::Preparing {
                    completed_segments,
                    total_segments,
                })
            }
            Preparation::Ready {
                manifest,
                directory,
            } => (manifest, directory),
        };
    let render = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("Original rendition missing")?
        .to_owned();
    let hash = manifest.commitment()?;
    let root = io::open_directory(data)?;
    let registry = io::private_directory(&root, "metered-film-registrations")?;
    let directory = io::private_directory(&registry, &hash)?;
    io::lock_operation(&directory, limits, Instant::now() + Duration::from_secs(30))?;
    if let Some(stored) = read(&directory)? {
        return Ok(ResultState::Ready(existing_receipt(
            &stored,
            &manifest,
            identity,
            &binding.producer,
            &binding.asset.project_id,
            &pin.app_audience,
        )?));
    }
    let mut receipt = Receipt {
        version: 1,
        app_audience: pin.app_audience.clone(),
        node_did: pin.node_did.clone(),
        producer: binding.producer.clone(),
        project_id: binding.asset.project_id.clone(),
        content_id: format!("metered_{hash}"),
        manifest_sha256: hash,
        source_sha256: manifest.source_sha256.clone(),
        size_bytes: manifest
            .segments
            .iter()
            .map(|s| s.size)
            .sum::<u64>()
            .to_string(),
        duration_micros: manifest.segments.iter().map(|s| s.duration_micros).sum(),
        interval_micros: manifest.policy.interval_micros,
        price_sats: manifest.policy.price_sats,
        ownership_cap_sats: manifest.policy.ownership_cap_sats,
        issued_at: now,
        signature: String::new(),
    };
    receipt.signature = identity.sign(&receipt.preimage()?);
    receipt.validate(identity, &manifest)?;
    let stored = Stored {
        receipt: receipt.clone(),
        manifest,
        render_sha256: render,
    };
    let bytes = serde_json::to_vec(&stored)?;
    anyhow::ensure!(
        bytes.len() <= 32 * 1024 * 1024,
        "Film registration too large"
    );
    let mut pending = super::film_pending::create(&directory)?;
    pending.file.write_all(&bytes)?;
    pending
        .file
        .set_permissions(std::fs::Permissions::from_mode(0o400))?;
    pending.file.sync_all()?;
    io::publish_file(&directory, &pending.name, "registration.json")?;
    directory.sync_all()?;
    Ok(ResultState::Ready(receipt))
}
fn read(directory: &std::fs::File) -> Result<Option<Stored>> {
    let file = match io::open_at(
        directory,
        "registration.json",
        libc::O_RDONLY | libc::O_NONBLOCK,
        0,
    ) {
        Ok(v) => v,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file() && meta.mode() & 0o7777 == 0o400 && meta.len() <= 32 * 1024 * 1024,
        "Invalid original film registration"
    );
    let mut bytes = Vec::new();
    file.take(32 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= 32 * 1024 * 1024,
        "Film registration too large"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}
pub(crate) fn load(data: &Path, identity: &NodeIdentity, content: &str) -> Result<Stored> {
    let hash = content
        .strip_prefix("metered_")
        .context("Invalid metered film")?;
    anyhow::ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Invalid metered film"
    );
    let root = io::open_directory(data)?;
    let registry = io::open_at(
        &root,
        "metered-film-registrations",
        libc::O_RDONLY | libc::O_DIRECTORY,
        0,
    )?;
    let directory = io::open_at(&registry, hash, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    let stored = read(&directory)?.context("Original film unavailable")?;
    anyhow::ensure!(
        stored.receipt.content_id == content
            && stored.render_sha256.len() == 64
            && stored
                .render_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Original film registry changed"
    );
    stored.receipt.validate(identity, &stored.manifest)?;
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::super::film::{film_key, Segment};
    use super::*;
    #[tokio::test]
    async fn film_receipt_binds_original_project_and_every_rate_field() {
        let root = tempfile::tempdir().unwrap();
        let identity = NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let node = identity.did_key().unwrap();
        let mut manifest = Manifest {
            film_key: film_key(
                &node,
                "indeedhub",
                &"aa".repeat(32),
                "film-a",
                &"bb".repeat(32),
            )
            .unwrap(),
            source_sha256: "bb".repeat(32),
            policy: Policy {
                interval_micros: 60_000_000,
                price_sats: 10,
                ownership_cap_sats: Some(100),
            },
            segments: vec![Segment {
                sha256: "cc".repeat(32),
                size: 1024,
                duration_micros: 6_000_000,
            }],
        };
        let hash = manifest.commitment().unwrap();
        let mut receipt = Receipt {
            version: 1,
            app_audience: "indeedhub".into(),
            node_did: node,
            producer: "aa".repeat(32),
            project_id: "film-a".into(),
            content_id: format!("metered_{hash}"),
            manifest_sha256: hash,
            source_sha256: manifest.source_sha256.clone(),
            size_bytes: "1024".into(),
            duration_micros: 6_000_000,
            interval_micros: 60_000_000,
            price_sats: 10,
            ownership_cap_sats: Some(100),
            issued_at: 1000,
            signature: String::new(),
        };
        receipt.signature = identity.sign(&receipt.preimage().unwrap());
        receipt.validate(&identity, &manifest).unwrap();
        let stored = Stored {
            receipt: receipt.clone(),
            manifest: manifest.clone(),
            // This is the original revision's cache key. A later publication
            // revision can stage identical clear segments under another key.
            render_sha256: "11".repeat(32),
        };
        assert_eq!(
            existing_receipt(
                &stored,
                &manifest,
                &identity,
                &receipt.producer,
                &receipt.project_id,
                &receipt.app_audience
            )
            .unwrap()
            .signature,
            receipt.signature
        );
        let invalid_cache_key = Stored {
            receipt: receipt.clone(),
            manifest: manifest.clone(),
            render_sha256: "../old-render".into(),
        };
        assert!(existing_receipt(
            &invalid_cache_key,
            &manifest,
            &identity,
            &receipt.producer,
            &receipt.project_id,
            &receipt.app_audience
        )
        .is_err());
        let other_identity = NodeIdentity::load_or_create(&root.path().join("other-identity"))
            .await
            .unwrap();
        assert!(existing_receipt(
            &stored,
            &manifest,
            &other_identity,
            &receipt.producer,
            &receipt.project_id,
            &receipt.app_audience
        )
        .is_err());
        let mut different_manifest = manifest.clone();
        different_manifest.segments[0].sha256 = "dd".repeat(32);
        assert!(existing_receipt(
            &stored,
            &different_manifest,
            &identity,
            &receipt.producer,
            &receipt.project_id,
            &receipt.app_audience
        )
        .is_err());
        let mut different_source = manifest.clone();
        different_source.source_sha256 = "ee".repeat(32);
        assert!(existing_receipt(
            &stored,
            &different_source,
            &identity,
            &receipt.producer,
            &receipt.project_id,
            &receipt.app_audience
        )
        .is_err());
        let mut different_policy = manifest.clone();
        different_policy.policy.price_sats += 1;
        assert!(existing_receipt(
            &stored,
            &different_policy,
            &identity,
            &receipt.producer,
            &receipt.project_id,
            &receipt.app_audience
        )
        .is_err());
        for (producer, project, audience) in [
            (
                "bb".repeat(32),
                receipt.project_id.clone(),
                receipt.app_audience.clone(),
            ),
            (
                receipt.producer.clone(),
                "film-b".into(),
                receipt.app_audience.clone(),
            ),
            (
                receipt.producer.clone(),
                receipt.project_id.clone(),
                "another-app".into(),
            ),
        ] {
            assert!(existing_receipt(
                &stored, &manifest, &identity, &producer, &project, &audience
            )
            .is_err());
        }
        for field in [
            "project", "audience", "producer", "cap", "price", "duration", "source",
        ] {
            let mut changed = receipt.clone();
            match field {
                "project" => changed.project_id = "film-b".into(),
                "audience" => changed.app_audience = "other".into(),
                "producer" => changed.producer = "dd".repeat(32),
                "cap" => changed.ownership_cap_sats = Some(101),
                "price" => changed.price_sats = 11,
                "duration" => changed.duration_micros += 1,
                _ => changed.source_sha256 = "ee".repeat(32),
            }
            // Even a freshly signed receipt cannot transplant another film's manifest.
            changed.signature = identity.sign(&changed.preimage().unwrap());
            assert!(changed.validate(&identity, &manifest).is_err(), "{field}");
        }
        manifest.segments[0].sha256 = "ff".repeat(32);
        assert!(receipt.validate(&identity, &manifest).is_err());
    }
}
