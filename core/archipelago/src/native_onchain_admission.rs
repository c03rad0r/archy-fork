//! Rail-separated current-publication admission, before a receiving address is
//! allocated. The service key is pinned by installation, never by the buyer.
use crate::{
    content_lightning::Binding,
    content_onchain::ChainNetwork,
    identity::NodeIdentity,
    media_registration::{InstallationPin, Receipt},
    native_rental_checkout::Publication,
};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

const DOMAIN: &str = "archipelago.indeehub.native-onchain-admission.v1";
const PROOF: &str = "archipelago.indeehub.native-onchain-admission.request.v1";
const REQUEST: &str = "archipelago.indeehub.native-onchain-admission.request-binding.v1";
const RESPONSE: &str = "archipelago.indeehub.native-onchain-admission.response.v1";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reply {
    version: u8,
    issued_at: u64,
    request_sha256: String,
    result: Outcome,
    signature: String,
}
#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "lowercase", deny_unknown_fields)]
enum Outcome {
    Admitted { admission: Admission },
    Absent {},
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Admission {
    version: u8,
    node_did: String,
    app_audience: String,
    operation_id: String,
    buyer_did: String,
    binding_sha256: String,
    publication: Publication,
    admitted_at: u64,
}
fn commitment(
    binding: &Binding,
    network: ChainNetwork,
    publication: &Publication,
) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&json!([
        "archipelago.indeehub.onchain-creation.v1",
        binding,
        network,
        publication.id
    ]))?)))
}
fn receipt_canonical(
    receipt: &Receipt,
    pin: &InstallationPin,
    identity: &NodeIdentity,
) -> Result<String> {
    anyhow::ensure!(
        receipt.node_did == pin.node_did
            && receipt.app_audience == pin.app_audience
            && pin.node_did == identity.did_key()?
            && receipt.payment_methods.iter().any(|r| r == "onchain")
            && NodeIdentity::verify(
                &identity.pubkey_hex(),
                &receipt.preimage()?,
                &receipt.signature
            )?,
        "Original on-chain registration changed"
    );
    let mut value: Value = serde_json::from_slice(&receipt.preimage()?)?;
    value
        .as_array_mut()
        .context("Invalid receipt")?
        .push(json!(receipt.signature));
    Ok(serde_json::to_string(&value)?)
}
fn verify_reply(
    bytes: &[u8],
    key: &str,
    request_hash: &str,
    hash: &str,
    pin: &InstallationPin,
    binding: &Binding,
    publication: &Publication,
    now: u64,
) -> Result<()> {
    anyhow::ensure!(bytes.len() <= 64 * 1024, "Admission reply too large");
    let reply: Reply = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        reply.version == 1
            && reply.request_sha256 == request_hash
            && reply.issued_at <= now.saturating_add(30)
            && now <= reply.issued_at.saturating_add(60),
        "Stale admission reply"
    );
    let Outcome::Admitted { admission: a } = reply.result else {
        anyhow::bail!("Not offered")
    };
    anyhow::ensure!(
        a.version == 1
            && a.node_did == pin.node_did
            && a.app_audience == pin.app_audience
            && a.operation_id == binding.id
            && a.buyer_did == binding.buyer_did
            && a.binding_sha256 == hash
            && &a.publication == publication
            && a.admitted_at <= reply.issued_at,
        "Original admission changed"
    );
    let e = serde_json::to_value(&a.publication)?;
    let canonical = serde_json::to_string(&json!([
        "admitted",
        1,
        a.node_did,
        a.app_audience,
        a.operation_id,
        a.buyer_did,
        a.binding_sha256,
        [
            e["id"],
            e["pubkey"],
            e["created_at"],
            e["kind"],
            e["tags"],
            e["content"],
            e["sig"]
        ],
        a.admitted_at
    ]))?;
    let preimage =
        serde_json::to_vec(&json!([RESPONSE, reply.issued_at, request_hash, canonical]))?;
    anyhow::ensure!(
        NodeIdentity::verify(key, &preimage, &reply.signature)?,
        "Invalid pinned admission signature"
    );
    a.publication.verify_fresh(a.admitted_at)?;
    Ok(())
}
pub(crate) async fn admit(
    data: &Path,
    pin: &InstallationPin,
    identity: &NodeIdentity,
    binding: &Binding,
    network: ChainNetwork,
    publication: &Publication,
    receipt: &Receipt,
) -> Result<()> {
    binding.validate()?;
    let expected = publication.selection("onchain")?;
    publication.verify_registration(receipt)?;
    let rental = binding.rental.as_ref().context("Timed rental required")?;
    anyhow::ensure!(
        binding.seller_did == expected.seller_did
            && binding.content_id == expected.content_id
            && binding.price_sats == expected.price_sats
            && rental.content_sha256 == expected.sha256
            && rental.viewing_seconds == expected.viewing_seconds
            && rental.content_size.to_string() == receipt.size_bytes
            && rental.terms_sha256 == crate::registered_media::terms(receipt)?,
        "On-chain rental terms changed"
    );
    let config = crate::native_rental_admission_client::AdmissionConfig::load(data, pin)?;
    let hash = commitment(binding, network, publication)?;
    let canonical = serde_json::to_string(&json!([
        DOMAIN,
        pin.node_did,
        pin.app_audience,
        binding.id,
        binding.buyer_did,
        hash,
        publication.id,
        receipt_canonical(receipt, pin, identity)?
    ]))?;
    let issued = u64::try_from(chrono::Utc::now().timestamp())?;
    use rand::RngCore;
    let mut nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let nonce = hex::encode(nonce);
    let preimage = serde_json::to_string(&json!([PROOF, "admit", issued, nonce, canonical]))?;
    let signature = identity.sign(preimage.as_bytes());
    let request_hash = hex::encode(Sha256::digest(serde_json::to_vec(&json!([
        REQUEST, preimage, signature
    ]))?));
    let body = serde_json::to_vec(
        &json!({"version":1,"action":"admit","issuedAt":issued,"nonce":nonce,
        "intent":{"version":1,"operationId":binding.id,"buyerPublicKey":hex::encode(crate::identity::pubkey_bytes_from_did_key(&binding.buyer_did)?),
        "bindingSha256":hash,"publicationEventId":publication.id,"receipt":receipt},"signature":signature}),
    )?;
    let response = config.onchain_admit(&body).await?;
    verify_reply(
        &response,
        &config.service_public_key,
        &request_hash,
        &hash,
        pin,
        binding,
        publication,
        u64::try_from(chrono::Utc::now().timestamp())?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn onchain_admission_reply_binds_service_request_and_original_publication() {
        let (root, selected, binding) = crate::content_onchain_rental::fixture().await;
        let service = NodeIdentity::load_or_create(&root.path().join("service"))
            .await
            .unwrap();
        let node = NodeIdentity::load_existing(&root.path().join("identity"))
            .await
            .unwrap();
        let pin = InstallationPin {
            node_did: node.did_key().unwrap(),
            app_audience: "fixture".into(),
        };
        let request_hash = "ab".repeat(32);
        let hash = commitment(&binding, ChainNetwork::Regtest, &selected.publication).unwrap();
        let p = &selected.publication;
        let event = serde_json::to_value(p).unwrap();
        let canonical = serde_json::to_string(&json!([
            "admitted",
            1,
            pin.node_did,
            pin.app_audience,
            binding.id,
            binding.buyer_did,
            hash,
            [
                event["id"],
                event["pubkey"],
                event["created_at"],
                event["kind"],
                event["tags"],
                event["content"],
                event["sig"]
            ],
            1100
        ]))
        .unwrap();
        let preimage =
            serde_json::to_vec(&json!([RESPONSE, 1100, request_hash, canonical])).unwrap();
        let reply = json!({"version":1,"issuedAt":1100,"requestSha256":request_hash,"result":{"state":"admitted","admission":{"version":1,"nodeDid":pin.node_did,"appAudience":pin.app_audience,"operationId":binding.id,"buyerDid":binding.buyer_did,"bindingSha256":hash,"publication":p,"admittedAt":1100}},"signature":service.sign(&preimage)});
        let encoded = serde_json::to_vec(&reply).unwrap();
        let verify = |bytes: &[u8], req: &str, now| {
            verify_reply(
                bytes,
                &service.pubkey_hex(),
                req,
                &hash,
                &pin,
                &binding,
                p,
                now,
            )
        };
        verify(&encoded, &request_hash, 1100).unwrap();
        assert!(verify(&encoded, &"cd".repeat(32), 1100).is_err());
        assert!(verify(&encoded, &request_hash, 1161).is_err());
        assert!(verify(&encoded, &request_hash, 1069).is_err());
        let mut altered = reply.clone();
        altered["result"]["admission"]["operationId"] = json!(uuid::Uuid::new_v4().to_string());
        assert!(verify(&serde_json::to_vec(&altered).unwrap(), &request_hash, 1100).is_err());
        let mut cross_rail = reply;
        cross_rail["signature"] = json!(service.sign(
            &serde_json::to_vec(&json!([
                "archipelago.indeehub.native-lightning-admission.response.v1",
                1100,
                request_hash,
                canonical
            ]))
            .unwrap()
        ));
        assert!(verify(
            &serde_json::to_vec(&cross_rail).unwrap(),
            &request_hash,
            1100
        )
        .is_err());
    }
}
