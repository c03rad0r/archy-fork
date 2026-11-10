//! Signed catalog selection for the native Cashu checkout. This is an
//! expectation, never media ownership, settlement, or permission to Start.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_purchase_caller::ExpectedRental;
    use nostr_sdk::{EventBuilder, Keys, Kind, Tag, Timestamp};

    fn fixture() -> (Publication, ExpectedRental) {
        let expected = ExpectedRental {
            publication: None,
            seller_did: crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap(),
            content_id: "registered_fixture".into(),
            sha256: "ab".repeat(32),
            price_sats: 8,
            viewing_seconds: 3600,
        };
        let terms = serde_json::json!({"nodeDid":expected.seller_did,"contentId":expected.content_id,
            "sha256":expected.sha256,"priceSats":8,"viewingSeconds":3600,"paymentMethods":["cashu"]});
        let tags = [
            ("d", "project".into()),
            ("title", "Fixture".into()),
            ("protocol", "archipelago-rental-v1".into()),
            ("t", "archipelago-rental-v1".into()),
            ("rental", terms.to_string()),
            ("expiration", "2000".into()),
        ]
        .into_iter()
        .map(|(k, v)| Tag::parse(vec![k.to_owned(), v]).unwrap());
        let event = EventBuilder::new(Kind::Custom(34235), "fixture")
            .tags(tags)
            .custom_created_at(Timestamp::from(1000u64))
            .sign_with_keys(&Keys::generate())
            .unwrap();
        (
            serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap(),
            expected,
        )
    }

    #[test]
    fn signed_selection_rejects_foreign_changed_terms_and_tampered_signature() {
        let (publication, expected) = fixture();
        publication.verify(&expected).unwrap();
        for field in [
            "seller_did",
            "content_id",
            "sha256",
            "price_sats",
            "viewing_seconds",
        ] {
            let mut changed = serde_json::to_value(&expected).unwrap();
            changed[field] = match field {
                "price_sats" => serde_json::json!(9),
                "viewing_seconds" => serde_json::json!(3601),
                _ => serde_json::json!("foreign"),
            };
            assert!(
                publication
                    .verify(&serde_json::from_value(changed).unwrap())
                    .is_err(),
                "{field}"
            );
        }
        let mut tampered = publication.clone();
        tampered.content.push('x');
        assert!(tampered.verify(&expected).is_err());
        tampered = publication.clone();
        tampered.pubkey = "03".repeat(32);
        assert!(tampered.verify(&expected).is_err());
        publication.verify_fresh(1999).unwrap();
        assert!(publication.verify_fresh(2000).is_err());
        assert!(publication.verify_fresh(900).is_err());
        // Historical verification must still work after expiry for recovery.
        publication.verify(&expected).unwrap();
    }

    #[tokio::test]
    async fn original_publication_survives_restart_and_cannot_be_replaced() {
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let (publication, _) = fixture();
        {
            let journal = crate::content_purchase::Journal::open(root.path())
                .await
                .unwrap();
            journal
                .retain_rental_publication(&id, &publication)
                .await
                .unwrap();
        }
        let journal = crate::content_purchase::Journal::open(root.path())
            .await
            .unwrap();
        journal
            .check_rental_publication(&id, &publication)
            .await
            .unwrap();
        journal
            .retain_rental_publication(&id, &publication)
            .await
            .unwrap();
        let (foreign, _) = fixture();
        assert!(journal
            .retain_rental_publication(&id, &foreign)
            .await
            .is_err());
        assert!(journal
            .check_rental_publication(&uuid::Uuid::new_v4().to_string(), &publication)
            .await
            .is_err());
        journal
            .check_rental_publication(&id, &publication)
            .await
            .unwrap();
    }

    #[test]
    fn signed_producer_must_match_native_registration_not_client_ownership() {
        let (publication, expected) = fixture();
        // Metadata seam: signature/authenticated native storage is checked by
        // registered_metadata before this comparison, not by these fields.
        let receipt = crate::media_registration::Receipt {
            version: 1,
            request_id: uuid::Uuid::new_v4().to_string(),
            nonce: "ab".repeat(32),
            app_audience: "fixture".into(),
            node_did: expected.seller_did,
            producer: publication.pubkey.clone(),
            project_id: "project".into(),
            price_sats: 8,
            viewing_seconds: 3600,
            expires_at: 2000,
            content_id: expected.content_id,
            sha256: expected.sha256,
            size_bytes: "1024".into(),
            payment_methods: vec!["cashu".into()],
            issued_at: 1000,
            signature: "fixture".into(),
        };
        publication.verify_registration(&receipt).unwrap();
        let mut changed = receipt.clone();
        changed.producer = "03".repeat(32);
        assert!(publication.verify_registration(&changed).is_err());
        changed = receipt.clone();
        changed.project_id = "another-project".into();
        assert!(publication.verify_registration(&changed).is_err());
        changed = receipt.clone();
        changed.payment_methods.push("lightning".into());
        assert!(publication.verify_registration(&changed).is_err());
        changed = receipt;
        changed.price_sats += 1;
        assert!(publication.verify_registration(&changed).is_err());
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Terms {
    node_did: String,
    content_id: String,
    sha256: String,
    price_sats: u64,
    viewing_seconds: u64,
    payment_methods: Vec<String>,
}

impl Publication {
    fn tag(&self, name: &str) -> Result<&str> {
        let mut found = self
            .tags
            .iter()
            .filter(|t| t.first().map(String::as_str) == Some(name));
        let tag = found.next().context("Missing signed rental tag")?;
        anyhow::ensure!(
            tag.len() == 2 && found.next().is_none(),
            "Ambiguous signed rental tag"
        );
        Ok(&tag[1])
    }

    fn terms(&self) -> Result<Terms> {
        let bytes = serde_json::to_vec(self)?;
        anyhow::ensure!(
            bytes.len() <= 32 * 1024
                && matches!(self.kind, 34235 | 34236)
                && self.tags.len() <= 128
                && self.tags.iter().all(|t| t.len() <= 16),
            "Invalid signed rental publication"
        );
        let event: nostr_sdk::Event = serde_json::from_slice(&bytes)?;
        event.verify()?;
        anyhow::ensure!(
            matches!(self.tag("protocol")?, "archipelago-rental-v1" | "archipelago-film-v2")
                && self
                    .tags
                    .iter()
                    .any(|t| t.len() == 2 && t[0] == "t" && t[1] == self.tag("protocol").unwrap_or("")),
            "Unsupported rental publication"
        );
        let project = self.tag("d")?;
        anyhow::ensure!(
            !project.is_empty()
                && project.len() <= 128
                && project
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "Invalid signed project"
        );
        let title = self.tag("title")?;
        anyhow::ensure!(
            !title.trim().is_empty() && title.encode_utf16().count() <= 240,
            "Invalid signed title"
        );
        let terms: Terms = serde_json::from_str(self.tag("rental")?)?;
        anyhow::ensure!(
            terms.price_sats > 0
                && terms.price_sats <= 9_007_199_254_740_991
                && (1..=31_536_000).contains(&terms.viewing_seconds)
                && terms.payment_methods.len() <= 5
                && terms.payment_methods.iter().all(|r| matches!(
                    r.as_str(),
                    "cashu" | "lightning" | "lightning-cashu" | "fedimint" | "onchain"
                ))
                && terms
                    .payment_methods
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == terms.payment_methods.len(),
            "Native rental: Not offered"
        );
        Ok(terms)
    }

    pub(crate) fn verify(
        &self,
        expected: &crate::content_purchase_caller::ExpectedRental,
    ) -> Result<()> {
        let terms = self.terms()?;
        anyhow::ensure!(
            terms.payment_methods.iter().any(|r| r == "cashu"),
            "Native Cashu: Not offered"
        );
        anyhow::ensure!(
            terms.node_did == expected.seller_did
                && terms.content_id == expected.content_id
                && terms.sha256 == expected.sha256
                && terms.price_sats == expected.price_sats
                && terms.viewing_seconds == expected.viewing_seconds,
            "Selected signed rental terms changed"
        );
        Ok(())
    }

    pub(crate) fn selection(
        &self,
        rail: &str,
    ) -> Result<crate::content_purchase_caller::ExpectedRental> {
        let terms = self.terms()?;
        anyhow::ensure!(
            matches!(rail, "cashu" | "lightning" | "onchain")
                && terms.payment_methods.iter().any(|r| r == rail),
            "Not offered"
        );
        Ok(crate::content_purchase_caller::ExpectedRental {
            publication: Some(self.clone()),
            seller_did: terms.node_did,
            content_id: terms.content_id,
            sha256: terms.sha256,
            price_sats: terms.price_sats,
            viewing_seconds: terms.viewing_seconds,
        })
    }

    pub(crate) fn verify_fresh(&self, now: u64) -> Result<()> {
        self.terms()?;
        anyhow::ensure!(
            self.created_at <= now.saturating_add(60),
            "Future rental publication"
        );
        // NIP-40 expiration, if present, is a new-checkout restriction only.
        if self
            .tags
            .iter()
            .any(|t| t.first().map(String::as_str) == Some("expiration"))
        {
            let expires: u64 = self.tag("expiration")?.parse()?;
            anyhow::ensure!(now < expires, "Rental publication expired");
        }
        Ok(())
    }

    pub(crate) fn verify_registration(
        &self,
        receipt: &crate::media_registration::Receipt,
    ) -> Result<()> {
        let terms = self.terms()?;
        anyhow::ensure!(
            self.pubkey == receipt.producer
                && self.tag("d")? == receipt.project_id
                && terms.node_did == receipt.node_did
                && terms.content_id == receipt.content_id
                && terms.sha256 == receipt.sha256
                && terms.price_sats == receipt.price_sats
                && terms.viewing_seconds == receipt.viewing_seconds
                && terms.payment_methods == receipt.payment_methods,
            "Signed producer or registered rental terms changed"
        );
        Ok(())
    }
}
