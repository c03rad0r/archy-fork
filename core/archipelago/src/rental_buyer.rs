//! Native-only rail-correct rental authority. No fabricated Cashu contract and
//! no bearer capability in process-local handle bindings or browser responses.
use crate::content_purchase::Contract;
use anyhow::{Context, Result};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Original {
    Cashu(Contract),
    Onchain(crate::content_lightning::Binding, String),
    Lightning(crate::content_lightning::Binding, String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Purchase {
    pub id: String,
    pub buyer_did: String,
    pub seller_did: String,
    pub content_id: String,
    pub content_size: u64,
    pub viewing_seconds: u64,
    original: Original,
}
// Deliberately no Debug/Serialize: only native callers may use the capability.
pub(crate) struct Resolved {
    pub purchase: Purchase,
    pub capability: String,
}
impl Purchase {
    // This projection is not proof by itself. Every use resolves the original
    // durable journal again; only load() supplies an authenticated capability.
    pub(crate) fn cashu(contract: Contract, viewing_seconds: u64) -> Self {
        Self {
            id: contract.id.clone(),
            buyer_did: contract.buyer_did.clone(),
            seller_did: contract.seller_did.clone(),
            content_id: contract.content_id.clone(),
            content_size: contract.content_size,
            viewing_seconds,
            original: Original::Cashu(contract),
        }
    }
    pub async fn resolve(&self, data_dir: &Path) -> Result<Resolved> {
        let current = load(data_dir, &self.id).await?;
        anyhow::ensure!(
            &current.purchase == self,
            "Original rental purchase changed"
        );
        Ok(current)
    }
}
pub(crate) async fn load(data_dir: &Path, id: &str) -> Result<Resolved> {
    {
        let journal = crate::content_purchase::Journal::open(data_dir).await?;
        if let Some(record) = journal.buyer(id).await? {
            // Present Cashu records are authoritative even when invalid/unpaid:
            // never fall through to a different rail after failed validation.
            record.contract.validate()?;
            let capability = record
                .receipt()
                .context("Original purchase is not settled")?
                .capability
                .clone();
            let envelope = journal
                .protocol_envelope("buyer", id)
                .await?
                .context("Original rental terms missing")?;
            anyhow::ensure!(
                envelope.contract()? == record.contract,
                "Original rental envelope changed"
            );
            let duration = envelope
                .offer
                .viewing_seconds
                .context("Purchase is not a timed rental")?;
            anyhow::ensure!(
                duration > 0 && duration <= 31_536_000,
                "Invalid original rental duration"
            );
            return Ok(Resolved {
                purchase: Purchase::cashu(record.contract, duration),
                capability,
            });
        }
    }
    let journal = crate::content_lightning::Journal::open(data_dir).await?;
    let Some(buyer) = journal.buyer(id)? else {
        let record = crate::content_onchain::Journal::read_existing(data_dir, id)?
            .context("Original rental purchase missing")?;
        anyhow::ensure!(record.settled, "Original on-chain rental is not settled");
        let authority = record
            .rental_authority
            .context("Original rental grant missing")?;
        authority.validate(
            &record.binding,
            record
                .quote
                .as_ref()
                .context("Original rental quote missing")?,
        )?;
        let terms = authority
            .binding
            .rental
            .as_ref()
            .context("Original timed terms missing")?;
        return Ok(Resolved {
            purchase: Purchase {
                id: authority.binding.id.clone(),
                buyer_did: authority.binding.buyer_did.clone(),
                seller_did: authority.binding.seller_did.clone(),
                content_id: authority.binding.content_id.clone(),
                content_size: terms.content_size,
                viewing_seconds: terms.viewing_seconds,
                original: Original::Onchain(authority.binding, authority.address_sha256),
            },
            capability: authority.capability,
        });
    };
    let authority = journal
        .buyer_rental_authority(&buyer.binding)?
        .context("Original rental authority missing; recover without paying again")?;
    let terms = authority
        .binding
        .rental
        .as_ref()
        .context("Purchase is not a timed rental")?;
    let purchase = Purchase {
        id: authority.binding.id.clone(),
        buyer_did: authority.binding.buyer_did.clone(),
        seller_did: authority.binding.seller_did.clone(),
        content_id: authority.binding.content_id.clone(),
        content_size: terms.content_size,
        viewing_seconds: terms.viewing_seconds,
        original: Original::Lightning(authority.binding, authority.payment_hash),
    };
    Ok(Resolved {
        purchase,
        capability: authority.capability,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_lightning::{Binding, BuyerRecord, Journal, Phase};
    fn binding() -> Binding {
        Binding {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([1; 32])).unwrap(),
            seller_did: crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap(),
            content_id: format!("registered_{}", uuid::Uuid::new_v4()),
            price_sats: 8,
            rental: Some(crate::registered_rental_terms::RegisteredRentalTerms {
                version: 1,
                content_sha256: "ab".repeat(32),
                content_size: 1024,
                terms_sha256: "cd".repeat(32),
                viewing_seconds: 3600,
            }),
        }
    }
    async fn saved(data: &Path, b: &Binding, settled: bool, grant: bool) -> Option<String> {
        let journal = Journal::open(data).await.unwrap();
        let mut seller = journal.prepare_seller(b.clone()).unwrap();
        seller.phase = if settled {
            Phase::Settled
        } else {
            Phase::Issued
        };
        journal.save_seller(&seller).unwrap();
        journal
            .save_buyer(&BuyerRecord {
                binding: b.clone(),
                seller_onion: "original.onion".into(),
                external_exposure: false,
                native_retired: false,
                native_replacement: None,
                native_dispatched: false,
                native_result: None,
                last: Some(seller.status()),
            })
            .unwrap();
        if grant {
            let authority = journal.rental_authority(b).unwrap();
            journal
                .retain_buyer_rental_authority(
                    b,
                    &b.seller_did,
                    &authority.payment_hash,
                    &authority.capability,
                )
                .unwrap();
            Some(authority.capability)
        } else {
            None
        }
    }
    #[tokio::test]
    async fn lightning_purchase_reopens_original_grant_and_revalidates_handle_binding() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let cap = saved(root.path(), &b, true, true).await.unwrap();
        let loaded = load(root.path(), &b.id).await.unwrap();
        assert_eq!(loaded.capability, cap);
        assert_eq!(loaded.purchase.content_size, 1024);
        assert_eq!(loaded.purchase.viewing_seconds, 3600);
        assert!(
            matches!(&loaded.purchase.original, Original::Lightning(original, _) if original == &b)
        );
        assert!(!format!("{:?}", loaded.purchase).contains(&cap));
        assert_eq!(
            loaded
                .purchase
                .resolve(root.path())
                .await
                .unwrap()
                .capability,
            cap
        );
        let mut changed = loaded.purchase.clone();
        changed.viewing_seconds += 1;
        assert!(changed.resolve(root.path()).await.is_err());
        changed = loaded.purchase.clone();
        changed.buyer_did = b.seller_did.clone();
        assert!(changed.resolve(root.path()).await.is_err());
    }
    #[tokio::test]
    async fn missing_unsettled_or_unissued_grants_never_create_playback_authority() {
        for (settled, present) in [(false, false), (true, false)] {
            let root = tempfile::tempdir().unwrap();
            let b = binding();
            assert!(load(root.path(), &b.id).await.is_err());
            saved(root.path(), &b, settled, present).await;
            assert!(load(root.path(), &b.id).await.is_err());
            let journal = Journal::open(root.path()).await.unwrap();
            assert!(journal.buyer_rental_authority(&b).unwrap().is_none());
        }
    }
    #[tokio::test]
    async fn cashu_keeps_original_contract_receipt_and_envelope_duration() {
        use crate::content_purchase_protocol::{Envelope, Offer};
        use crate::wallet::purchase_fee_plan::{FeePlan, KeysetPlan};
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        let envelope = Envelope {
            offer: Offer {
                id: b.id.clone(),
                buyer_did: b.buyer_did,
                seller_did: b.seller_did,
                content_id: b.content_id,
                filename: "movie.mp4".into(),
                mime_type: "video/mp4".into(),
                content_sha256: "ab".repeat(32),
                content_size: 1024,
                viewing_seconds: Some(3600),
                terms_sha256: "cd".repeat(32),
                network: crate::wallet::ecash::EcashNetwork::Mainnet,
                mint_url: "https://mint.invalid".into(),
                seller_net_sats: 7,
                offered_at: 1000,
                expires_at: 2000,
            },
            fee_plan: FeePlan::from_shape(
                "https://mint.invalid",
                vec![KeysetPlan {
                    keyset_id: "0011223344556677".into(),
                    denominations: vec![8],
                    input_fee_ppk: 1000,
                }],
            )
            .unwrap(),
        };
        let contract = envelope.contract().unwrap();
        let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
        let c = bitcoin::secp256k1::PublicKey::from_secret_key(
            &bitcoin::secp256k1::Secp256k1::new(),
            &key,
        )
        .to_string();
        let token = crate::wallet::cashu::CashuToken::new(
            &contract.mint_url,
            vec![crate::wallet::cashu::Proof {
                id: "0011223344556677".into(),
                amount: 8,
                secret: "fixture-original".into(),
                c,
            }],
        )
        .serialize()
        .unwrap();
        let journal = crate::content_purchase::Journal::open(root.path())
            .await
            .unwrap();
        journal.prepare_buyer(&contract, 1100).await.unwrap();
        journal
            .save_protocol_envelope("buyer", &envelope)
            .await
            .unwrap();
        let seller = journal.prepare_seller(&contract, 1100).await.unwrap();
        journal
            .record_acceptance(
                &contract,
                &seller.acceptance().unwrap(),
                &contract.seller_did,
            )
            .await
            .unwrap();
        journal.record_token(&contract, &token).await.unwrap();
        journal
            .record_incoming_token(&contract, &token)
            .await
            .unwrap();
        journal.record_settlement(&contract, 7).await.unwrap();
        let receipt = journal.issue_receipt(&contract).await.unwrap();
        journal.record_receipt(&contract, &receipt).await.unwrap();
        drop(journal);
        let loaded = load(root.path(), &contract.id).await.unwrap();
        assert_eq!(loaded.purchase.original, Original::Cashu(contract));
        assert_eq!(loaded.purchase.viewing_seconds, 3600);
        assert_eq!(loaded.capability, receipt.capability);
        assert_eq!(
            loaded
                .purchase
                .resolve(root.path())
                .await
                .unwrap()
                .capability,
            receipt.capability
        );
    }
    #[tokio::test]
    async fn present_unpaid_cashu_record_cannot_fall_through_to_lightning_grant() {
        let root = tempfile::tempdir().unwrap();
        let b = binding();
        saved(root.path(), &b, true, true).await;
        let original = load(root.path(), &b.id).await.unwrap().purchase;
        let contract = Contract {
            version: 1,
            id: b.id.clone(),
            buyer_did: b.buyer_did.clone(),
            seller_did: b.seller_did.clone(),
            content_id: b.content_id.clone(),
            content_sha256: "ab".repeat(32),
            content_size: 1024,
            terms_sha256: "cd".repeat(32),
            network: crate::wallet::ecash::EcashNetwork::Mainnet,
            mint_url: "https://mint.invalid".into(),
            gross_token_sats: 8,
            minimum_net_sats: 7,
            offered_at: 1000,
            expires_at: 2000,
        };
        let journal = crate::content_purchase::Journal::open(root.path())
            .await
            .unwrap();
        journal.prepare_buyer(&contract, 1100).await.unwrap();
        drop(journal);
        assert!(load(root.path(), &b.id).await.is_err());
        assert!(original.resolve(root.path()).await.is_err());
    }
}
