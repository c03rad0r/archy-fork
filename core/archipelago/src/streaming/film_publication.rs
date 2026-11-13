//! Exact producer-signed v2 film selection and installation-pinned fresh admission.
use super::film_registration::Receipt;
use crate::{identity::NodeIdentity, media_registration::InstallationPin};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) const MANIFEST_ROUTE: &str = "/api/content/metered/manifest";
pub(crate) const PREPARE_ROUTE: &str = "/api/content/metered/prepare";
pub(crate) const SEGMENT_ROUTE: &str = "/api/content/metered/segment";
pub(crate) fn is_route(path: &str) -> bool {
    matches!(path, MANIFEST_ROUTE | PREPARE_ROUTE | SEGMENT_ROUTE)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Descriptor {
    pub version: u8,
    pub receipt: Receipt,
    pub manifest: super::film::Manifest,
}
#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Quote {
    Ready {
        status: super::film_seller::Status,
    },
    Payment {
        credit: super::film::Credit,
        offer: crate::content_purchase_protocol::Offer,
        status: super::film_seller::Status,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    pub id: String,
    pub pubkey: String,
    created_at: u64,
    kind: u16,
    tags: Vec<Vec<String>>,
    content: String,
    sig: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Metered {
    node_did: String,
    content_id: String,
    manifest_sha256: String,
    source_sha256: String,
    duration_micros: u64,
    interval_micros: u64,
    price_sats: u64,
    ownership_cap_sats: Option<u64>,
    payment_methods: Vec<String>,
}
impl Publication {
    pub(crate) fn one(&self, name: &str) -> Result<&str> {
        let tags: Vec<_> = self
            .tags
            .iter()
            .filter(|t| t.first().is_some_and(|v| v == name))
            .collect();
        anyhow::ensure!(
            tags.len() == 1 && tags[0].len() == 2,
            "Ambiguous film publication"
        );
        Ok(&tags[0][1])
    }
    pub(crate) fn destination(&self) -> Result<(String, String)> {
        let event: nostr_sdk::Event = serde_json::from_value(serde_json::to_value(self)?)?;
        event.verify()?;
        let t: Metered = serde_json::from_str(self.one("metered")?)?;
        Ok((t.node_did, t.content_id))
    }
    pub(crate) fn verify(&self, receipt: &Receipt, now: u64) -> Result<()> {
        let bytes = serde_json::to_vec(self)?;
        anyhow::ensure!(bytes.len() <= 32 * 1024, "Film publication too large");
        let event: nostr_sdk::Event = serde_json::from_slice(&bytes)?;
        event.verify()?;
        anyhow::ensure!(
            matches!(self.kind, 34235 | 34236)
                && self.pubkey == receipt.producer
                && self.created_at <= now.saturating_add(60)
                && self.tags.len() <= 128
                && self.tags.iter().all(|t| t.len() <= 16)
                && self.one("d")? == receipt.project_id
                && self.one("protocol")? == "archipelago-film-v2"
                && self.tags.iter().any(|t| t == &["t", "archipelago-film-v2"])
                && !self.one("title")?.trim().is_empty()
                && self.one("title")?.chars().count() <= 240,
            "Original film publication changed"
        );
        if self
            .tags
            .iter()
            .any(|t| t.first().is_some_and(|v| v == "expiration"))
        {
            let expiry = self.one("expiration")?;
            anyhow::ensure!(
                !expiry.is_empty()
                    && expiry.bytes().all(|b| b.is_ascii_digit())
                    && expiry.parse::<u64>()? > now,
                "Film publication expired"
            );
        }
        let terms: Metered = serde_json::from_str(self.one("metered")?)?;
        anyhow::ensure!(
            terms.node_did == receipt.node_did
                && terms.content_id == receipt.content_id
                && terms.manifest_sha256 == receipt.manifest_sha256
                && terms.source_sha256 == receipt.source_sha256
                && terms.duration_micros == receipt.duration_micros
                && terms.interval_micros == receipt.interval_micros
                && terms.price_sats == receipt.price_sats
                && terms.ownership_cap_sats == receipt.ownership_cap_sats
                && terms.payment_methods == ["cashu"],
            "Original metered terms changed"
        );
        // A metered buyer never interprets an optional rental as free access.
        // The app admission service independently validates the combined offer.
        if self
            .tags
            .iter()
            .any(|t| t.first().is_some_and(|v| v == "rental"))
        {
            let rental: serde_json::Value = serde_json::from_str(self.one("rental")?)?;
            anyhow::ensure!(
                rental.is_object()
                    && rental["nodeDid"] == receipt.node_did
                    && rental["sha256"] == receipt.source_sha256,
                "Combined film source changed"
            );
        }
        Ok(())
    }
}
fn request_preimage(
    buyer: &str,
    receipt: &Receipt,
    publication: &Publication,
    issued: u64,
    nonce: &str,
) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&json!([
        "archipelago.indeehub.metered-admission.request.v1",
        1,
        buyer,
        String::from_utf8(receipt.preimage()?)?,
        receipt.signature,
        publication.id,
        issued,
        nonce
    ]))?)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reply {
    version: u8,
    request_sha256: String,
    issued_at: u64,
    publication_id: String,
    manifest_sha256: String,
    signature: String,
}
fn verify_reply(
    bytes: &[u8],
    key: &str,
    request: &str,
    publication: &Publication,
    receipt: &Receipt,
    now: u64,
) -> Result<()> {
    anyhow::ensure!(bytes.len() <= 4096, "Film admission response too large");
    let reply: Reply = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        reply.version == 1
            && reply.request_sha256 == request
            && reply.publication_id == publication.id
            && reply.manifest_sha256 == receipt.manifest_sha256
            && reply.issued_at <= now.saturating_add(30)
            && now <= reply.issued_at.saturating_add(60),
        "Film admission response changed"
    );
    let preimage = serde_json::to_vec(&json!([
        "archipelago.indeehub.metered-admission.response.v1",
        reply.request_sha256,
        reply.issued_at,
        reply.publication_id,
        reply.manifest_sha256
    ]))?;
    anyhow::ensure!(
        NodeIdentity::verify(key, &preimage, &reply.signature)?,
        "Film admission service signature changed"
    );
    Ok(())
}
pub(crate) async fn admit(
    data: &Path,
    identity: &NodeIdentity,
    receipt: &Receipt,
    buyer_did: &str,
    publication: &Publication,
) -> Result<()> {
    let now = u64::try_from(chrono::Utc::now().timestamp())?;
    publication.verify(receipt, now)?;
    anyhow::ensure!(
        receipt.node_did == identity.did_key()?
            && buyer_did != receipt.node_did
            && NodeIdentity::verify(
                &identity.pubkey_hex(),
                &receipt.preimage()?,
                &receipt.signature
            )?,
        "Film admission identity changed"
    );
    let buyer = hex::encode(crate::identity::pubkey_bytes_from_did_key(buyer_did)?);
    let pin = InstallationPin {
        node_did: receipt.node_did.clone(),
        app_audience: receipt.app_audience.clone(),
    };
    let config = crate::native_rental_admission_client::AdmissionConfig::load(data, &pin)?;
    anyhow::ensure!(
        config.service_public_key != identity.pubkey_hex(),
        "Invalid admission signing role"
    );
    use rand::RngCore;
    let mut nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let nonce = hex::encode(nonce);
    let preimage = request_preimage(&buyer, receipt, publication, now, &nonce)?;
    let signature = identity.sign(&preimage);
    let hash = hex::encode(Sha256::digest(serde_json::to_vec(&json!([
        String::from_utf8(preimage)?,
        signature
    ]))?));
    let body = serde_json::to_vec(
        &json!({"version":1,"buyerPublicKey":buyer,"receipt":receipt,
        "publication":publication,"issuedAt":now,"nonce":nonce,"signature":signature}),
    )?;
    let response = config.metered_admit(&body).await?;
    let fresh = u64::try_from(chrono::Utc::now().timestamp())?;
    publication.verify(receipt, fresh)?;
    verify_reply(
        &response,
        &config.service_public_key,
        &hash,
        publication,
        receipt,
        fresh,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn film_publication_matches_app_signed_admission_wire_and_rejects_rebinding() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/metered-admission.json")).unwrap();
        let request = &fixture["request"];
        let receipt: Receipt = serde_json::from_value(request["receipt"].clone()).unwrap();
        let publication: Publication =
            serde_json::from_value(request["publication"].clone()).unwrap();
        let now = request["issuedAt"].as_u64().unwrap();
        publication.verify(&receipt, now).unwrap();
        let preimage = request_preimage(
            request["buyerPublicKey"].as_str().unwrap(),
            &receipt,
            &publication,
            now,
            request["nonce"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(preimage.clone()).unwrap(),
            fixture["requestPreimage"].as_str().unwrap()
        );
        assert!(NodeIdentity::verify(
            fixture["pin"]["publicKey"].as_str().unwrap(),
            &preimage,
            request["signature"].as_str().unwrap()
        )
        .unwrap());
        let hash = hex::encode(Sha256::digest(
            serde_json::to_vec(&json!([
                String::from_utf8(preimage).unwrap(),
                request["signature"]
            ]))
            .unwrap(),
        ));
        let bytes = serde_json::to_vec(&fixture["response"]).unwrap();
        let key = fixture["servicePublicKey"].as_str().unwrap();
        verify_reply(&bytes, key, &hash, &publication, &receipt, now).unwrap();
        assert!(verify_reply(&bytes, key, &"00".repeat(32), &publication, &receipt, now).is_err());
        assert!(verify_reply(&bytes, key, &hash, &publication, &receipt, now + 61).is_err());
        assert!(verify_reply(
            &bytes,
            fixture["pin"]["publicKey"].as_str().unwrap(),
            &hash,
            &publication,
            &receipt,
            now
        )
        .is_err());
        let mut changed = receipt.clone();
        changed.price_sats += 1;
        assert!(publication.verify(&changed, now).is_err());
        changed = receipt.clone();
        changed.source_sha256 = "00".repeat(32);
        assert!(publication.verify(&changed, now).is_err());
        let mut altered = publication.clone();
        altered.content.push('x');
        assert!(altered.verify(&receipt, now).is_err());
        let mut response = fixture["response"].clone();
        response["manifestSha256"] = json!("ab".repeat(32));
        assert!(verify_reply(
            &serde_json::to_vec(&response).unwrap(),
            key,
            &hash,
            &publication,
            &receipt,
            now
        )
        .is_err());
    }
    #[test]
    fn film_peer_listener_exposes_only_exact_metered_routes() {
        for path in [MANIFEST_ROUTE, PREPARE_ROUTE, SEGMENT_ROUTE] {
            assert!(is_route(path));
            assert!(crate::server::is_peer_allowed_path(path));
        }
        for path in [
            "/api/content/metered",
            "/api/content/metered/segment/extra",
            "/api/content/metered/segment?key=secret",
            "/api/content/metered/key",
            "/archipelago/native/metered-master/segment",
            "/archipelago/native/metered-admissions/admit",
        ] {
            assert!(!is_route(path));
            assert!(!crate::server::is_peer_allowed_path(path));
        }
    }
}
