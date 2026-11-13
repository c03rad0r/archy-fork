//! Immutable publication/registration selection for native on-chain rentals.
use crate::{
    content_lightning::{Binding, RetainedFile},
    content_onchain::ChainNetwork,
    identity::NodeIdentity,
    media_registration::Receipt,
    native_rental_checkout::Publication,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Metadata {
    pub receipt: Receipt,
    pub network: ChainNetwork,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub publication: Publication,
    pub metadata: Metadata,
    pub external: bool,
}
impl Selection {
    pub(crate) fn binding(&self, id: String, buyer: String) -> Result<Binding> {
        let selected = self.publication.selection("onchain")?;
        let receipt = &self.metadata.receipt;
        self.publication.verify_registration(receipt)?;
        anyhow::ensure!(
            selected.price_sats >= 546
                && NodeIdentity::verify(
                    &hex::encode(crate::identity::pubkey_bytes_from_did_key(
                        &selected.seller_did
                    )?),
                    &receipt.preimage()?,
                    &receipt.signature
                )?,
            "Invalid on-chain registration"
        );
        let binding = Binding {
            id,
            buyer_did: buyer,
            seller_did: selected.seller_did,
            content_id: selected.content_id,
            price_sats: selected.price_sats,
            rental: Some(crate::registered_rental_terms::RegisteredRentalTerms {
                version: 1,
                content_sha256: selected.sha256,
                content_size: receipt.size_bytes.parse()?,
                terms_sha256: crate::registered_media::terms(receipt)?,
                viewing_seconds: selected.viewing_seconds,
            }),
        };
        binding.validate()?;
        Ok(binding)
    }
    pub(crate) fn verify(&self, binding: &Binding) -> Result<()> {
        anyhow::ensure!(
            self.binding(binding.id.clone(), binding.buyer_did.clone())? == *binding,
            "Original on-chain selection changed"
        );
        Ok(())
    }
}
pub(crate) fn verify_source(binding: &Binding, source: &RetainedFile) -> Result<()> {
    if let Some(rental) = &binding.rental {
        anyhow::ensure!(
            rental.content_sha256 == source.sha256 && rental.content_size == source.size,
            "Original registered bytes changed"
        );
    }
    Ok(())
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Authority {
    pub binding: Binding,
    pub network: ChainNetwork,
    pub address_sha256: String,
    pub capability: String,
}
impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RentalAuthority")
            .field("operation_id", &self.binding.id)
            .finish_non_exhaustive()
    }
}
impl Authority {
    pub(crate) fn validate(
        &self,
        binding: &Binding,
        quote: &crate::content_onchain::Quote,
    ) -> Result<()> {
        use sha2::{Digest, Sha256};
        binding.rental.as_ref().context("Timed rental required")?;
        anyhow::ensure!(
            &self.binding == binding
                && quote.binding == *binding
                && self.network == quote.network
                && self.address_sha256 == hex::encode(Sha256::digest(quote.address.as_bytes()))
                && self.capability.len() == 64
                && self.capability.bytes().all(|c| c.is_ascii_hexdigit()),
            "Original on-chain grant changed"
        );
        verify_source(binding, &quote.source)
    }
}

#[cfg(test)]
pub(crate) async fn fixture() -> (tempfile::TempDir, Selection, Binding) {
    use nostr_sdk::{EventBuilder, Keys, Kind, Tag, Timestamp};
    let root = tempfile::tempdir().unwrap();
    let node = NodeIdentity::load_or_create(&root.path().join("identity"))
        .await
        .unwrap();
    let producer = Keys::generate();
    let content = format!("registered_{}", uuid::Uuid::new_v4());
    let terms = serde_json::json!({"nodeDid":node.did_key().unwrap(),"contentId":content,"sha256":"ab".repeat(32),"priceSats":1000,"viewingSeconds":3600,"paymentMethods":["onchain"]});
    let tags = [
        ("d", "project".into()),
        ("title", "Film".into()),
        ("protocol", "archipelago-rental-v1".into()),
        ("t", "archipelago-rental-v1".into()),
        ("rental", terms.to_string()),
        ("expiration", "2000".into()),
    ]
    .into_iter()
    .map(|(k, v)| Tag::parse(vec![k.to_string(), v]).unwrap());
    let event = EventBuilder::new(Kind::Custom(34235), "film")
        .tags(tags)
        .custom_created_at(Timestamp::from(1000u64))
        .sign_with_keys(&producer)
        .unwrap();
    let publication: Publication =
        serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap();
    let mut receipt = Receipt {
        version: 1,
        request_id: uuid::Uuid::new_v4().to_string(),
        nonce: "ab".repeat(32),
        app_audience: "fixture".into(),
        node_did: node.did_key().unwrap(),
        producer: publication.pubkey.clone(),
        project_id: "project".into(),
        price_sats: 1000,
        viewing_seconds: 3600,
        expires_at: 2000,
        content_id: content,
        sha256: "ab".repeat(32),
        size_bytes: "1024".into(),
        payment_methods: vec!["onchain".into()],
        issued_at: 1000,
        signature: String::new(),
    };
    receipt.signature = node.sign(&receipt.preimage().unwrap());
    let selected = Selection {
        publication,
        metadata: Metadata {
            receipt,
            network: ChainNetwork::Regtest,
        },
        external: false,
    };
    let binding = selected
        .binding(
            uuid::Uuid::new_v4().to_string(),
            crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap(),
        )
        .unwrap();
    (root, selected, binding)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn signed_onchain_selection_pins_original_bytes_price_and_producer() {
        let (_root, selection, binding) = fixture().await;
        selection.verify(&binding).unwrap();
        let mut changed = selection.clone();
        changed.metadata.receipt.price_sats += 1;
        assert!(changed.verify(&binding).is_err());
        changed = selection.clone();
        changed.metadata.receipt.signature = "00".repeat(64);
        assert!(changed.verify(&binding).is_err());
        let mut wrong = binding.clone();
        wrong.price_sats += 1;
        assert!(selection.verify(&wrong).is_err());
        wrong = binding.clone();
        wrong.rental.as_mut().unwrap().viewing_seconds += 1;
        assert!(selection.verify(&wrong).is_err());
        assert!(verify_source(
            &binding,
            &RetainedFile {
                sha256: "cd".repeat(32),
                size: 1024,
                filename: "film.mp4".into(),
                mime_type: "video/mp4".into()
            }
        )
        .is_err());
    }
}
