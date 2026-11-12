use super::RpcHandler;
use crate::{
    content_lightning::Phase as LightningPhase, content_purchase::BuyerPhase,
    content_purchase_caller::PurchaseTransport, content_purchase_transport::FipsPurchaseTransport,
    native_rental_checkout::Publication,
};
use anyhow::{Context, Result};
use std::future::Future;

/// Constructed only after the original seller verifies an expired settled
/// viewing period. This is an admission proof for one *different* offered rail,
/// never payment authority or a substitute for the original journal.
pub(super) struct VerifiedExpiredRental {
    old_operation_id: String,
    old_method: &'static str,
    buyer: String,
    seller: String,
    content: String,
    publication: Publication,
}

impl VerifiedExpiredRental {
    pub(super) fn matches(
        &self,
        old_method: &str,
        old_operation_id: &str,
        buyer: &str,
        seller: &str,
        content: &str,
        publication: &Publication,
    ) -> bool {
        self.old_method == old_method
            && self.old_operation_id == old_operation_id
            && self.buyer == buyer
            && self.seller == seller
            && self.content == content
            && self.publication == *publication
    }
}

impl RpcHandler {
    /// Caller holds content_payment_admission. A fresh cross-rail rental must
    /// identify the exact old settled operation; an old local receipt alone
    /// cannot authorize another charge. The seller's signed route checks the
    /// old capability and expiry before this proof is returned.
    pub(super) async fn verify_cross_rail_renewal(
        &self,
        publication: &Publication,
        buyer: &str,
        seller: &str,
        content: &str,
        target_method: &str,
        renew_expired: bool,
        old_operation_id: Option<&str>,
    ) -> Result<Option<VerifiedExpiredRental>> {
        let data = self.config.data_dir.clone();
        self.verify_cross_rail_renewal_with_inspect(
            publication,
            buyer,
            seller,
            content,
            target_method,
            renew_expired,
            old_operation_id,
            move |seller, onion, content, old_id, capability, duration| async move {
                let transport = FipsPurchaseTransport::load(data, onion).await?;
                anyhow::ensure!(transport.seller_did() == seller, "Original seller changed");
                transport
                    .inspect_rental_selection(&content, &old_id, &capability, duration)
                    .await
            },
        )
        .await
    }

    async fn verify_cross_rail_renewal_with_inspect<F, Fut>(
        &self,
        publication: &Publication,
        buyer: &str,
        seller: &str,
        content: &str,
        target_method: &str,
        renew_expired: bool,
        old_operation_id: Option<&str>,
        inspect: F,
    ) -> Result<Option<VerifiedExpiredRental>>
    where
        F: FnOnce(String, String, String, String, String, u64) -> Fut,
        Fut: Future<Output = Result<serde_json::Value>>,
    {
        let Some(old_id) = old_operation_id else {
            return Ok(None);
        };
        anyhow::ensure!(renew_expired, "Original rental renewal was not requested");
        anyhow::ensure!(
            uuid::Uuid::parse_str(old_id)?.to_string() == old_id,
            "Invalid original rental operation"
        );
        let selected = publication.selection(target_method)?;
        anyhow::ensure!(
            selected.seller_did == seller && selected.content_id == content,
            "Signed rental renewal changed"
        );

        let data = &self.config.data_dir;
        let mut old: Vec<(&'static str, String, String)> = Vec::new();
        if let Some(record) = crate::content_onchain::Journal::read_existing(data, old_id)? {
            let selection = record
                .rental_selection
                .as_ref()
                .context("Original on-chain rental selection missing")?;
            anyhow::ensure!(
                record.binding.buyer_did == buyer
                    && record.binding.seller_did == seller
                    && record.binding.content_id == content
                    && selection.publication == *publication
                    && record.settled,
                "Original on-chain rental is not settled for this film"
            );
            selection.verify(&record.binding)?;
            let authority = record
                .rental_authority
                .as_ref()
                .context("Original on-chain rental authority missing")?;
            old.push((
                "onchain",
                record.seller_onion.clone(),
                authority.capability.clone(),
            ));
        }
        if let Some(journal) = crate::content_lightning::Journal::inspect(data).await? {
            if let Some(record) = journal.buyer(old_id)? {
                let selection = journal
                    .checkout_buyer(old_id)?
                    .context("Original Lightning rental selection missing")?;
                anyhow::ensure!(
                    record.binding.buyer_did == buyer
                        && record.binding.seller_did == seller
                        && record.binding.content_id == content
                        && selection.publication == *publication
                        && selection.binding == record.binding
                        && record.last.as_ref().is_some_and(|status| {
                            status.binding == record.binding
                                && status.state == LightningPhase::Settled
                        }),
                    "Original Lightning rental is not settled for this film"
                );
                let authority = journal
                    .buyer_rental_authority(&record.binding)?
                    .context("Original Lightning rental authority missing")?;
                old.push((
                    "lightning",
                    record.seller_onion.clone(),
                    authority.capability,
                ));
            }
        }
        if let Some(journal) = crate::content_purchase::Journal::inspect(data).await? {
            if let Some(record) = journal.buyer(old_id).await? {
                anyhow::ensure!(
                    record.contract.buyer_did == buyer
                        && record.contract.seller_did == seller
                        && record.contract.content_id == content
                        && matches!(
                            record.phase,
                            BuyerPhase::ReceiptSaved | BuyerPhase::Delivered
                        ),
                    "Original ecash rental is not settled for this film"
                );
                let (receipt, duration) = journal
                    .original_settled_rental(&record.contract, publication)
                    .await?;
                anyhow::ensure!(
                    duration == selected.viewing_seconds,
                    "Original rental duration changed"
                );
                let onion =
                    crate::content_purchase_transport::seller_onion_for_did(data, seller).await?;
                old.push(("cashu", onion, receipt.capability));
            }
        }
        anyhow::ensure!(
            old.len() == 1,
            "Original settled rental is ambiguous or unavailable"
        );
        let (old_method, onion, capability) = old.pop().unwrap();
        anyhow::ensure!(
            old_method != target_method,
            "Use the original rail renewal path"
        );
        let window = inspect(
            seller.to_string(),
            onion,
            content.to_string(),
            old_id.to_string(),
            capability,
            selected.viewing_seconds,
        )
        .await?;
        anyhow::ensure!(
            window["state"] == "expired"
                && window["expires_at"].as_u64().is_some_and(|end| {
                    end <= u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0)
                }),
            "Original viewing period is still available"
        );
        Ok(Some(VerifiedExpiredRental {
            old_operation_id: old_id.to_string(),
            old_method,
            buyer: buyer.to_string(),
            seller: seller.to_string(),
            content: content.to_string(),
            publication: publication.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        content_lightning::RetainedFile,
        content_onchain::{ChainNetwork, Journal, Phase, Quote, Record},
        content_onchain_rental::{Authority, Metadata, Selection},
        identity::NodeIdentity,
        media_registration::Receipt,
    };
    use nostr_sdk::{EventBuilder, Keys, Kind, Tag, Timestamp};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    struct Fixture {
        root: tempfile::TempDir,
        handler: RpcHandler,
        publication: Publication,
        buyer: String,
        seller: String,
        content: String,
        operation_ids: Vec<String>,
    }

    async fn fixture(count: usize) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let node = NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let seller = node.did_key().unwrap();
        let buyer = crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap();
        let producer = Keys::generate();
        let content = format!("registered_{}", uuid::Uuid::new_v4());
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let terms = json!({"nodeDid":seller,"contentId":content,"sha256":"ab".repeat(32),
            "priceSats":600,"viewingSeconds":1800,
            "paymentMethods":["cashu","lightning","onchain"]});
        let tags = [
            ("d", "project".to_string()),
            ("title", "Cross rail renewal fixture".to_string()),
            ("protocol", "archipelago-rental-v1".to_string()),
            ("t", "archipelago-rental-v1".to_string()),
            ("rental", terms.to_string()),
            ("expiration", (now + 3600).to_string()),
        ]
        .into_iter()
        .map(|(key, value)| Tag::parse(vec![key.to_string(), value]).unwrap());
        let event = EventBuilder::new(Kind::Custom(34235), "fixture")
            .tags(tags)
            .custom_created_at(Timestamp::from(now))
            .sign_with_keys(&producer)
            .unwrap();
        let publication: Publication =
            serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap();
        let mut receipt = Receipt {
            version: 1,
            request_id: uuid::Uuid::new_v4().to_string(),
            nonce: "ab".repeat(32),
            app_audience: "fixture".into(),
            node_did: seller.clone(),
            producer: publication.pubkey.clone(),
            project_id: "project".into(),
            price_sats: 600,
            viewing_seconds: 1800,
            expires_at: now + 3600,
            content_id: content.clone(),
            sha256: "ab".repeat(32),
            size_bytes: "1024".into(),
            payment_methods: vec!["cashu".into(), "lightning".into(), "onchain".into()],
            issued_at: now,
            signature: String::new(),
        };
        receipt.signature = node.sign(&receipt.preimage().unwrap());
        let selection = Selection {
            publication: publication.clone(),
            metadata: Metadata {
                receipt,
                network: ChainNetwork::Regtest,
            },
            external: true,
        };
        let onion = format!("{}.onion", "a".repeat(56));
        let address = bitcoin::Address::from_script(
            &bitcoin::ScriptBuf::from_bytes(
                hex::decode(format!("0014{}", "11".repeat(20))).unwrap(),
            ),
            bitcoin::Network::Regtest,
        )
        .unwrap()
        .to_string();
        let mut operation_ids = Vec::new();
        for ordinal in 0..count {
            let id = uuid::Uuid::new_v4().to_string();
            let binding = selection.binding(id.clone(), buyer.clone()).unwrap();
            let journal = Journal::open(root.path(), &id).await.unwrap();
            let quote = Quote {
                binding: binding.clone(),
                address: address.clone(),
                network: ChainNetwork::Regtest,
                source: RetainedFile {
                    sha256: "ab".repeat(32),
                    size: 1024,
                    filename: "film.mp4".into(),
                    mime_type: "video/mp4".into(),
                },
            };
            let mut record = Record::new(binding.clone(), onion.clone()).unwrap();
            record.phase = Phase::Quoted;
            record.quote = Some(quote);
            record.rental_selection = Some(selection.clone());
            record.settled = true;
            record.rental_settled_at = Some(now - 3600);
            record.rental_authority = Some(Authority {
                binding,
                network: ChainNetwork::Regtest,
                address_sha256: hex::encode(Sha256::digest(address.as_bytes())),
                capability: format!("{ordinal:064x}"),
            });
            journal.save(&record).unwrap();
            operation_ids.push(id);
        }
        let mut config = crate::config::Config::default();
        config.data_dir = root.path().to_path_buf();
        let handler = RpcHandler::new(
            config,
            std::sync::Arc::new(crate::state::StateManager::new()),
            std::sync::Arc::new(crate::monitoring::MetricsStore::new()),
            crate::session::SessionStore::new_for_tests(root.path().join("sessions.json")),
            None,
            None,
        )
        .await
        .unwrap();
        Fixture {
            root,
            handler,
            publication,
            buyer,
            seller,
            content,
            operation_ids,
        }
    }

    #[tokio::test]
    async fn settled_onchain_rental_requires_seller_confirmed_expiry_before_cashu_renewal() {
        let test = fixture(1).await;
        let id = &test.operation_ids[0];
        let expected_seller = test.seller.clone();
        let expected_content = test.content.clone();
        let expected_id = id.clone();
        let before = std::fs::read(
            test.root
                .path()
                .join("content-onchain")
                .join(format!("{id}.json")),
        )
        .unwrap();
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let active = test.handler.verify_cross_rail_renewal_with_inspect(
            &test.publication, &test.buyer, &test.seller, &test.content,
            "cashu", true, Some(id),
            |_, _, _, _, _, _| async move { Ok(json!({"state":"active","expires_at":now+100})) },
        ).await;
        assert!(active
            .err()
            .unwrap()
            .to_string()
            .contains("still available"));
        let proven = test
            .handler
            .verify_cross_rail_renewal_with_inspect(
                &test.publication,
                &test.buyer,
                &test.seller,
                &test.content,
                "cashu",
                true,
                Some(id),
                move |seller, _, content, old_id, capability, duration| async move {
                    assert_eq!(seller, expected_seller);
                    assert_eq!(content, expected_content);
                    assert_eq!(old_id, expected_id);
                    assert_eq!(capability, format!("{:064x}", 0));
                    assert_eq!(duration, 1800);
                    Ok(json!({"state":"expired","expires_at":now-1}))
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert!(proven.matches(
            "onchain",
            id,
            &test.buyer,
            &test.seller,
            &test.content,
            &test.publication
        ));
        assert!(!proven.matches(
            "onchain",
            &uuid::Uuid::new_v4().to_string(),
            &test.buyer,
            &test.seller,
            &test.content,
            &test.publication
        ));
        assert_eq!(
            std::fs::read(
                test.root
                    .path()
                    .join("content-onchain")
                    .join(format!("{id}.json"))
            )
            .unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn renewal_selects_exact_original_among_multiple_saved_settled_operations() {
        let test = fixture(2).await;
        let before: Vec<Vec<u8>> = test
            .operation_ids
            .iter()
            .map(|id| {
                std::fs::read(
                    test.root
                        .path()
                        .join("content-onchain")
                        .join(format!("{id}.json")),
                )
                .unwrap()
            })
            .collect();
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        for (index, id) in test.operation_ids.iter().enumerate() {
            let expected_id = id.clone();
            let expected_capability = format!("{index:064x}");
            let proof = test
                .handler
                .verify_cross_rail_renewal_with_inspect(
                    &test.publication,
                    &test.buyer,
                    &test.seller,
                    &test.content,
                    "lightning",
                    true,
                    Some(id),
                    move |_, _, _, old_id, capability, _| async move {
                        assert_eq!(old_id, expected_id);
                        assert_eq!(capability, expected_capability);
                        Ok(json!({"state":"expired","expires_at":now-1}))
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert!(proof.matches(
                "onchain",
                id,
                &test.buyer,
                &test.seller,
                &test.content,
                &test.publication
            ));
        }
        let foreign = uuid::Uuid::new_v4().to_string();
        let missing = test
            .handler
            .verify_cross_rail_renewal_with_inspect(
                &test.publication,
                &test.buyer,
                &test.seller,
                &test.content,
                "cashu",
                true,
                Some(&foreign),
                |_, _, _, _, _, _| async {
                    panic!("seller inspect must not run for an unknown operation")
                },
            )
            .await;
        assert!(missing
            .err()
            .unwrap()
            .to_string()
            .contains("ambiguous or unavailable"));
        for (id, old) in test.operation_ids.iter().zip(before) {
            assert_eq!(
                std::fs::read(
                    test.root
                        .path()
                        .join("content-onchain")
                        .join(format!("{id}.json"))
                )
                .unwrap(),
                old
            );
        }
    }
}
