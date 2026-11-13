//! External Cashu funding for a signed rental. Never selects or spends node
//! wallet proofs. The exact token stays in the private original buyer journal;
//! only the authenticated seller's durable receipt authorizes playback.
use crate::{
    content_purchase::{canonical_mint, BuyerPhase, Journal},
    content_purchase_caller::{ExpectedRental, PurchaseConsent, PurchaseTransport, ReadyPurchase},
    content_purchase_protocol::{Envelope, Offer, SellerStatus, Settlement},
    wallet::{
        cashu::{CashuToken, KeysetInfo},
        mint_client::MintClient,
        purchase_fee_plan::{FeePlan, KeysetPlan},
    },
};
use anyhow::{Context, Result};
use std::{collections::BTreeMap, path::Path};

trait Keysets: Send + Sync {
    fn read(&self, mint: &str)
        -> impl std::future::Future<Output = Result<Vec<KeysetInfo>>> + Send;
}
struct MintKeysets;
impl Keysets for MintKeysets {
    async fn read(&self, mint: &str) -> Result<Vec<KeysetInfo>> {
        MintClient::new(mint)?.get_keysets().await
    }
}

fn fee_plan(encoded: &str, offer: &Offer, keysets: &[KeysetInfo]) -> Result<FeePlan> {
    anyhow::ensure!(encoded.len() <= 512 * 1024, "External token is too large");
    let token = CashuToken::deserialize(encoded)?;
    anyhow::ensure!(
        token.unit.as_deref().unwrap_or("sat") == "sat" && token.token.len() == 1,
        "Use one sat-denominated mint"
    );
    let entry = &token.token[0];
    anyhow::ensure!(
        canonical_mint(&entry.mint)? == offer.mint_url,
        "Use the offered mint"
    );
    let mut groups: BTreeMap<String, KeysetPlan> = BTreeMap::new();
    for proof in &entry.proofs {
        proof.c_as_pubkey()?;
        let matching: Vec<_> = keysets
            .iter()
            .filter(|key| crate::wallet::cashu::matches_stored_keyset_id(&proof.id, &key.id))
            .collect();
        anyhow::ensure!(
            matching.len() == 1 && matching[0].unit == "sat",
            "Unknown or ambiguous token keyset"
        );
        let key = matching[0];
        groups
            .entry(key.id.to_ascii_lowercase())
            .or_insert_with(|| KeysetPlan {
                keyset_id: key.id.to_ascii_lowercase(),
                denominations: vec![],
                input_fee_ppk: key.input_fee_ppk,
            })
            .denominations
            .push(proof.amount);
    }
    let plan = FeePlan::from_shape(&offer.mint_url, groups.into_values().collect())?;
    plan.validate_token(encoded)?;
    anyhow::ensure!(
        plan.net_sats >= offer.seller_net_sats && plan.gross_sats <= 9_007_199_254_740_991,
        "Token does not cover the price and redemption fees"
    );
    Ok(plan)
}

pub(crate) async fn purchase(
    data: &Path,
    buyer: &str,
    expected: &ExpectedRental,
    encoded: Option<&str>,
    maximum: u64,
    consent: Option<&PurchaseConsent>,
    transport: &impl PurchaseTransport,
) -> Result<ReadyPurchase> {
    purchase_with_keysets(
        data,
        buyer,
        expected,
        encoded,
        maximum,
        consent,
        transport,
        &MintKeysets,
    )
    .await
}

async fn purchase_with_keysets(
    data: &Path,
    buyer: &str,
    expected: &ExpectedRental,
    encoded: Option<&str>,
    maximum: u64,
    consent: Option<&PurchaseConsent>,
    transport: &impl PurchaseTransport,
    keys: &impl Keysets,
) -> Result<ReadyPurchase> {
    let publication = expected
        .publication
        .as_ref()
        .context("Signed rental required")?;
    publication.verify(expected)?;
    anyhow::ensure!(
        transport.seller_did() == expected.seller_did,
        "Original seller changed"
    );
    let original = {
        let journal = Journal::open(data).await?;
        let records: Vec<_> = journal
            .find_buyers(buyer, &expected.seller_did, &expected.content_id)
            .await?
            .into_iter()
            .filter(|record| !matches!(record.phase, BuyerPhase::Cancelled | BuyerPhase::Delivered))
            .collect();
        anyhow::ensure!(
            records.len() <= 1,
            "Recover original purchases before another payment"
        );
        records.into_iter().next()
    };
    let (record, envelope) = if let Some(record) = original {
        let token = record
            .external_token()
            .context("Recover the original node-wallet purchase")?;
        anyhow::ensure!(
            encoded.is_none_or(|value| value == token),
            "Original external token changed"
        );
        let journal = Journal::open(data).await?;
        journal
            .check_rental_publication(&record.contract.id, publication)
            .await?;
        let envelope = journal
            .protocol_envelope("buyer", &record.contract.id)
            .await?
            .context("Original payment terms missing")?;
        anyhow::ensure!(
            envelope.contract()? == record.contract,
            "Original payment terms changed"
        );
        expected.verify(&envelope.offer)?;
        envelope.fee_plan.validate_token(token)?;
        (record, envelope)
    } else {
        anyhow::ensure!(consent.is_none(), "Approval has no original quote");
        publication.verify_fresh(u64::try_from(chrono::Utc::now().timestamp())?)?;
        if let Some((completed_bytes, total_bytes)) = transport
            .prepare_offer(&expected.content_id, Some(expected))
            .await?
        {
            return Ok(ReadyPurchase::Preparing {
                completed_bytes,
                total_bytes,
            });
        }
        let id = uuid::Uuid::new_v4().to_string();
        let offer = transport.offer(&id, &expected.content_id).await?;
        offer.validate()?;
        anyhow::ensure!(
            offer.id == id && offer.buyer_did == buyer,
            "Original external offer changed"
        );
        expected.verify(&offer)?;
        let Some(encoded) = encoded else {
            return Ok(ReadyPurchase::ExternalTokenRequired {
                network: offer.network,
                mint_url: offer.mint_url,
                seller_net_sats: offer.seller_net_sats,
            });
        };
        let keys = keys.read(&offer.mint_url).await?;
        let plan = fee_plan(encoded, &offer, &keys)?;
        anyhow::ensure!(
            plan.gross_sats <= maximum,
            "External token exceeds approved amount"
        );
        // Hold the wallet mutation lock while checking both purses and retaining
        // the original. No wallet mutation or mint swap occurs on this path.
        let _wallet = crate::wallet::mutation::guard(data).await?;
        crate::wallet::ecash::check_external_funding(data, encoded).await?;
        let envelope = Envelope {
            offer,
            fee_plan: plan,
        };
        let contract = envelope.contract()?;
        let journal = Journal::open(data).await?;
        journal
            .retain_rental_publication(&contract.id, publication)
            .await?;
        journal.save_protocol_envelope("buyer", &envelope).await?;
        let record = journal
            .prepare_external_buyer(&contract, chrono::Utc::now().timestamp(), encoded)
            .await?;
        (record, envelope)
    };
    let contract = record.contract.clone();
    if record.phase == BuyerPhase::CancellationPending {
        cancel(data, &envelope, transport).await?;
        return Ok(ReadyPurchase::Cancelled {
            operation_id: contract.id,
        });
    }
    if let Some(receipt) = record.receipt() {
        return Ok(ReadyPurchase::Entitlement {
            contract,
            receipt: receipt.clone(),
        });
    }
    let token = record
        .external_token()
        .context("Original external funding missing")?
        .to_owned();
    let commitment = envelope.commitment()?;
    if record.phase == BuyerPhase::Intent {
        let Some(approval) = consent else {
            return Ok(ReadyPurchase::AwaitingConfirmation {
                operation_id: contract.id.clone(),
                envelope_sha256: commitment,
                gross_token_sats: contract.gross_token_sats,
                seller_net_sats: contract.minimum_net_sats,
                wallet_debit_sats: contract.gross_token_sats,
                expires_at: contract.expires_at,
                redemption_fee_sats: envelope.fee_plan.fee_sats,
                network: contract.network,
                mint_url: contract.mint_url.clone(),
            });
        };
        anyhow::ensure!(
            approval.operation_id == contract.id
                && approval.envelope_sha256 == commitment
                && approval.wallet_debit_sats == contract.gross_token_sats
                && maximum >= contract.gross_token_sats,
            "External payment approval changed"
        );
        let accepted = transport.accept(&envelope).await?;
        anyhow::ensure!(
            accepted.envelope_sha256 == commitment,
            "Seller accepted different terms"
        );
        Journal::open(data)
            .await?
            .record_acceptance(&contract, &accepted.acceptance, transport.seller_did())
            .await?;
    }
    // A retained acceptance follows explicit approval. Every replay uses this
    // token and operation ID; unknown responses never allocate a new purchase.
    let receipt = match transport.status(&envelope).await? {
        SellerStatus::Settled { receipt } => receipt,
        SellerStatus::Accepted => {
            let _wallet = crate::wallet::mutation::guard(data).await?;
            crate::wallet::ecash::check_external_funding(data, &token).await?;
            Journal::open(data)
                .await?
                .record_token(&contract, &token)
                .await?;
            transport
                .settle(&Settlement {
                    envelope,
                    token: token.clone(),
                })
                .await?
        }
        SellerStatus::Cancelled => anyhow::bail!(
            "Original external payment was cancelled; retain the token and recover it"
        ),
    };
    let journal = Journal::open(data).await?;
    // Lost replies can leave accepted state locally after seller settlement.
    journal.record_token(&contract, &token).await?;
    journal.record_receipt(&contract, &receipt).await?;
    Ok(ReadyPurchase::Entitlement { contract, receipt })
}

/// Caller holds the same cross-rail admission lock as purchase(). Seal locally
/// before asking the seller to cancel, so an old Pay callback cannot dispatch.
pub(crate) async fn cancel(
    data: &Path,
    envelope: &Envelope,
    transport: &impl PurchaseTransport,
) -> Result<()> {
    let contract = envelope.contract()?;
    anyhow::ensure!(
        contract.seller_did == transport.seller_did(),
        "Original cancellation seller changed"
    );
    {
        let journal = Journal::open(data).await?;
        let record = journal
            .buyer(&contract.id)
            .await?
            .context("Original external quote missing")?;
        anyhow::ensure!(
            record.external_token().is_some(),
            "Original payment source changed"
        );
        journal.begin_cancellation(&contract).await?;
    }
    let reply = transport.cancel(envelope).await?;
    anyhow::ensure!(
        reply.envelope_sha256 == envelope.commitment()?,
        "Original cancellation terms changed"
    );
    Journal::open(data)
        .await?
        .finish_cancellation(&contract, transport.seller_did())
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_purchase::{Acceptance, Receipt};
    use crate::content_purchase_protocol::{Accepted, Cancelled};
    use crate::wallet::{cashu::Proof, ecash::EcashNetwork};
    use nostr_sdk::{EventBuilder, Keys, Kind, Tag, Timestamp};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct FakeKeys(AtomicUsize);
    fn keyset() -> KeysetInfo {
        KeysetInfo {
            id: "0011223344556677".into(),
            unit: "sat".into(),
            active: true,
            input_fee_ppk: 1000,
        }
    }
    impl Keysets for FakeKeys {
        async fn read(&self, _: &str) -> Result<Vec<KeysetInfo>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![keyset()])
        }
    }
    struct Peer {
        base: Offer,
        accepts: AtomicUsize,
        settles: AtomicUsize,
        settled: AtomicBool,
    }
    impl Peer {
        fn receipt(&self, envelope: &Envelope) -> Receipt {
            Receipt {
                contract_hash: envelope.contract().unwrap().context_hash().unwrap(),
                amount_received: 7,
                capability: "ef".repeat(32),
            }
        }
    }
    impl PurchaseTransport for Peer {
        fn seller_did(&self) -> &str {
            &self.base.seller_did
        }
        fn seller_onion(&self) -> &str {
            "fixture.onion"
        }
        async fn offer(&self, id: &str, _: &str) -> Result<Offer> {
            Ok(Offer {
                id: id.into(),
                ..self.base.clone()
            })
        }
        async fn accept(&self, envelope: &Envelope) -> Result<Accepted> {
            self.accepts.fetch_add(1, Ordering::SeqCst);
            Ok(Accepted {
                envelope_sha256: envelope.commitment()?,
                acceptance: Acceptance {
                    contract_hash: envelope.contract()?.context_hash()?,
                    accepted_at: chrono::Utc::now().timestamp(),
                },
            })
        }
        async fn status(&self, envelope: &Envelope) -> Result<SellerStatus> {
            Ok(if self.settled.load(Ordering::SeqCst) {
                SellerStatus::Settled {
                    receipt: self.receipt(envelope),
                }
            } else {
                SellerStatus::Accepted
            })
        }
        async fn cancel(&self, envelope: &Envelope) -> Result<Cancelled> {
            anyhow::ensure!(
                !self.settled.load(Ordering::SeqCst),
                "Cannot cancel settlement"
            );
            Ok(Cancelled {
                envelope_sha256: envelope.commitment()?,
            })
        }
        async fn settle(&self, request: &Settlement) -> Result<Receipt> {
            request.envelope.fee_plan.validate_token(&request.token)?;
            self.settles.fetch_add(1, Ordering::SeqCst);
            self.settled.store(true, Ordering::SeqCst);
            anyhow::bail!("Lost settlement reply")
        }
    }
    fn fixture() -> (Peer, ExpectedRental, String) {
        let now = chrono::Utc::now().timestamp();
        let buyer = crate::identity::did_key_from_pubkey_hex(&"01".repeat(32)).unwrap();
        let seller = crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap();
        let offer = Offer {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: buyer,
            seller_did: seller.clone(),
            content_id: "registered_fixture".into(),
            filename: "film.mp4".into(),
            mime_type: "video/mp4".into(),
            content_sha256: "ab".repeat(32),
            content_size: 16,
            viewing_seconds: Some(3600),
            terms_sha256: "cd".repeat(32),
            network: EcashNetwork::Mainnet,
            mint_url: "https://mint.invalid".into(),
            seller_net_sats: 7,
            offered_at: now - 1,
            expires_at: now + 300,
        };
        let terms = serde_json::json!({"nodeDid":seller,"contentId":offer.content_id,"sha256":offer.content_sha256,"priceSats":7,"viewingSeconds":3600,"paymentMethods":["cashu"]});
        let tags = [
            ("d", "project".into()),
            ("title", "External token fixture".into()),
            ("protocol", "archipelago-rental-v1".into()),
            ("t", "archipelago-rental-v1".into()),
            ("rental", terms.to_string()),
            ("expiration", (now + 300).to_string()),
        ]
        .into_iter()
        .map(|(key, value)| Tag::parse(vec![key.to_owned(), value]).unwrap());
        let event = EventBuilder::new(Kind::Custom(34235), "")
            .tags(tags)
            .custom_created_at(Timestamp::from(now as u64))
            .sign_with_keys(&Keys::generate())
            .unwrap();
        let expected = ExpectedRental {
            publication: Some(
                serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap(),
            ),
            seller_did: seller,
            content_id: offer.content_id.clone(),
            sha256: offer.content_sha256.clone(),
            price_sats: 7,
            viewing_seconds: 3600,
        };
        let c = bitcoin::secp256k1::PublicKey::from_secret_key(
            &bitcoin::secp256k1::Secp256k1::new(),
            &bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap(),
        )
        .to_string();
        let token = CashuToken::new(
            &offer.mint_url,
            vec![Proof {
                id: keyset().id,
                amount: 8,
                secret: "external-secret".into(),
                c,
            }],
        )
        .serialize()
        .unwrap();
        (
            Peer {
                base: offer,
                accepts: AtomicUsize::new(0),
                settles: AtomicUsize::new(0),
                settled: AtomicBool::new(false),
            },
            expected,
            token,
        )
    }
    fn approval(result: ReadyPurchase) -> PurchaseConsent {
        match result {
            ReadyPurchase::AwaitingConfirmation {
                operation_id,
                envelope_sha256,
                wallet_debit_sats,
                ..
            } => PurchaseConsent {
                operation_id,
                envelope_sha256,
                wallet_debit_sats,
            },
            _ => panic!("Expected explicit confirmation"),
        }
    }
    #[tokio::test]
    async fn external_rental_quotes_without_spending_and_recovers_lost_settlement_without_native_wallet(
    ) {
        let root = tempfile::tempdir().unwrap();
        let (peer, expected, token) = fixture();
        let keys = FakeKeys(AtomicUsize::new(0));
        let buyer = &peer.base.buyer_did;
        assert!(matches!(
            purchase_with_keysets(root.path(), buyer, &expected, None, 8, None, &peer, &keys)
                .await
                .unwrap(),
            ReadyPurchase::ExternalTokenRequired { .. }
        ));
        assert_eq!(keys.0.load(Ordering::SeqCst), 0);
        let first = approval(
            purchase_with_keysets(
                root.path(),
                buyer,
                &expected,
                Some(&token),
                8,
                None,
                &peer,
                &keys,
            )
            .await
            .unwrap(),
        );
        assert_eq!(first.wallet_debit_sats, 8);
        let recovered = approval(
            purchase_with_keysets(root.path(), buyer, &expected, None, 8, None, &peer, &keys)
                .await
                .unwrap(),
        );
        assert_eq!(first.operation_id, recovered.operation_id);
        assert_eq!(first.envelope_sha256, recovered.envelope_sha256);
        assert_eq!(peer.accepts.load(Ordering::SeqCst), 0);
        assert_eq!(peer.settles.load(Ordering::SeqCst), 0);
        let wrong = PurchaseConsent {
            wallet_debit_sats: 7,
            ..recovered
        };
        assert!(purchase_with_keysets(
            root.path(),
            buyer,
            &expected,
            None,
            8,
            Some(&wrong),
            &peer,
            &keys
        )
        .await
        .is_err());
        assert_eq!(peer.accepts.load(Ordering::SeqCst), 0);
        assert!(purchase_with_keysets(
            root.path(),
            buyer,
            &expected,
            None,
            8,
            Some(&first),
            &peer,
            &keys
        )
        .await
        .is_err());
        let result =
            purchase_with_keysets(root.path(), buyer, &expected, None, 8, None, &peer, &keys)
                .await
                .unwrap();
        assert!(matches!(result, ReadyPurchase::Entitlement { .. }));
        assert_eq!(peer.accepts.load(Ordering::SeqCst), 1);
        assert_eq!(peer.settles.load(Ordering::SeqCst), 1);
        assert_eq!(keys.0.load(Ordering::SeqCst), 1);
        for path in [
            "wallet/ecash.json",
            "wallet/ecash.testnet.json",
            "wallet/send-operations",
        ] {
            assert!(!root.path().join(path).exists());
        }
        let journal = Journal::open(root.path()).await.unwrap();
        let record = journal.buyer(&first.operation_id).await.unwrap().unwrap();
        assert!(journal
            .prepare_buyer(&record.contract, chrono::Utc::now().timestamp())
            .await
            .is_err());
        assert_eq!(record.external_token(), Some(token.as_str()));
        assert!(!record.public_status().to_string().contains(&token));
        let history = journal.rental_history(buyer).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].operation_id, first.operation_id);
        let public = serde_json::to_string(&history).unwrap();
        assert!(!public.contains(&token));
        assert!(!public.contains("capability"));
        assert!(journal
            .rental_history(&peer.base.seller_did)
            .await
            .unwrap()
            .is_empty());
    }
    #[test]
    fn external_token_shape_binds_mint_unit_proofs_and_redemption_fee() {
        let (peer, _, encoded) = fixture();
        let plan = fee_plan(&encoded, &peer.base, &[keyset()]).unwrap();
        assert_eq!((plan.gross_sats, plan.net_sats, plan.fee_sats), (8, 7, 1));
        for change in 0..5 {
            let mut token = CashuToken::deserialize(&encoded).unwrap();
            match change {
                0 => token.token[0].mint = "https://other.invalid".into(),
                1 => token.unit = Some("usd".into()),
                2 => {
                    let proof = token.token[0].proofs[0].clone();
                    token.token[0].proofs.push(proof);
                }
                3 => token.token[0].proofs[0].amount = 4,
                _ => token.token[0].proofs[0].c = "invalid".into(),
            }
            assert!(fee_plan(&token.serialize().unwrap(), &peer.base, &[keyset()]).is_err());
        }
        assert!(fee_plan(&encoded, &peer.base, &[]).is_err());
    }

    #[tokio::test]
    async fn external_unpaid_quote_can_be_cancelled_but_old_approval_cannot_restart_it() {
        let root = tempfile::tempdir().unwrap();
        let (peer, expected, token) = fixture();
        let keys = FakeKeys(AtomicUsize::new(0));
        let buyer = &peer.base.buyer_did;
        let original = approval(
            purchase_with_keysets(
                root.path(),
                buyer,
                &expected,
                Some(&token),
                8,
                None,
                &peer,
                &keys,
            )
            .await
            .unwrap(),
        );
        let envelope = Journal::open(root.path())
            .await
            .unwrap()
            .protocol_envelope("buyer", &original.operation_id)
            .await
            .unwrap()
            .unwrap();
        cancel(root.path(), &envelope, &peer).await.unwrap();
        assert!(purchase_with_keysets(
            root.path(),
            buyer,
            &expected,
            None,
            8,
            Some(&original),
            &peer,
            &keys
        )
        .await
        .is_err());
        let journal = Journal::open(root.path()).await.unwrap();
        let record = journal
            .buyer(&original.operation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.phase, BuyerPhase::Cancelled);
        assert_eq!(record.external_token(), Some(token.as_str()));
        assert_eq!(peer.accepts.load(Ordering::SeqCst), 0);
        assert_eq!(peer.settles.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn external_input_cannot_bypass_proofs_reserved_on_either_node_network() {
        let root = tempfile::tempdir().unwrap();
        let (peer, expected, token) = fixture();
        let keys = FakeKeys(AtomicUsize::new(0));
        let decoded = CashuToken::deserialize(&token).unwrap();
        let mut wallet = crate::wallet::ecash::WalletState::default();
        wallet.proofs.push(crate::wallet::ecash::StoredProof {
            proof: decoded.token[0].proofs[0].clone(),
            mint_url: peer.base.mint_url.clone(),
            spent: false,
            reserved: true,
            reserved_by: Some("another-operation".into()),
            created_at: String::new(),
        });
        std::fs::create_dir_all(root.path().join("wallet")).unwrap();
        let bytes = serde_json::to_vec(&wallet).unwrap();
        for file in ["wallet/ecash.json", "wallet/ecash.testnet.json"] {
            std::fs::write(root.path().join(file), &bytes).unwrap();
            assert!(purchase_with_keysets(
                root.path(),
                &peer.base.buyer_did,
                &expected,
                Some(&token),
                8,
                None,
                &peer,
                &keys
            )
            .await
            .is_err());
            assert_eq!(std::fs::read(root.path().join(file)).unwrap(), bytes);
            std::fs::remove_file(root.path().join(file)).unwrap();
        }
        assert_eq!(peer.accepts.load(Ordering::SeqCst), 0);
        assert_eq!(peer.settles.load(Ordering::SeqCst), 0);
        assert!(Journal::open(root.path())
            .await
            .unwrap()
            .find_buyers(
                &peer.base.buyer_did,
                &peer.base.seller_did,
                &peer.base.content_id
            )
            .await
            .unwrap()
            .is_empty());
    }
}
