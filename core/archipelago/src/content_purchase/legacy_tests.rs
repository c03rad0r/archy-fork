//! Real protected journal/envelope/settlement fixtures; no mint or peer calls.
use super::*;
use crate::{
    content_purchase_caller as caller, content_purchase_protocol as protocol,
    native_rental_checkout::Publication,
    wallet::purchase_fee_plan::{FeePlan, KeysetPlan},
};

fn envelope() -> protocol::Envelope {
    protocol::Envelope {
        offer: protocol::Offer {
            id: uuid::Uuid::new_v4().to_string(),
            buyer_did: crate::identity::did_key_from_pubkey_hex(&"01".repeat(32)).unwrap(),
            seller_did: crate::identity::did_key_from_pubkey_hex(&"02".repeat(32)).unwrap(),
            content_id: "registered_legacy_fixture".into(),
            filename: "film.mp4".into(),
            mime_type: "video/mp4".into(),
            content_sha256: "ab".repeat(32),
            content_size: 1024,
            viewing_seconds: Some(3600),
            terms_sha256: "cd".repeat(32),
            network: EcashNetwork::Mainnet,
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
    }
}
fn publication(
    envelope: &protocol::Envelope,
    change: Option<(&str, serde_json::Value)>,
    key: u8,
) -> Publication {
    let offer = &envelope.offer;
    let mut terms = serde_json::json!({"nodeDid":offer.seller_did,"contentId":offer.content_id,"sha256":offer.content_sha256,
        "priceSats":offer.seller_net_sats,"viewingSeconds":offer.viewing_seconds,"paymentMethods":["cashu"]});
    if let Some((field, value)) = change {
        terms[field] = value;
    }
    let tags = [
        ("d", "project".into()),
        ("title", "Legacy fixture".into()),
        ("protocol", "archipelago-rental-v1".into()),
        ("t", "archipelago-rental-v1".into()),
        ("rental", terms.to_string()),
    ]
    .into_iter()
    .map(|(key, value)| nostr_sdk::Tag::parse(vec![key.to_owned(), value]).unwrap());
    let event = nostr_sdk::EventBuilder::new(nostr_sdk::Kind::Custom(34235), "fixture")
        .tags(tags)
        .custom_created_at(nostr_sdk::Timestamp::from(1000u64))
        .sign_with_keys(&nostr_sdk::Keys::parse(&hex::encode([key; 32])).unwrap())
        .unwrap();
    serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap()
}
async fn settled(journal: &Journal, envelope: &protocol::Envelope) -> Contract {
    let contract = envelope.contract().unwrap();
    journal
        .save_protocol_envelope("buyer", envelope)
        .await
        .unwrap();
    journal.prepare_buyer(&contract, 1100).await.unwrap();
    let seller = journal.prepare_seller(&contract, 1100).await.unwrap();
    journal
        .record_acceptance(
            &contract,
            &seller.acceptance().unwrap(),
            &contract.seller_did,
        )
        .await
        .unwrap();
    let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
    let point =
        bitcoin::secp256k1::PublicKey::from_secret_key(&bitcoin::secp256k1::Secp256k1::new(), &key)
            .to_string();
    let token = CashuToken::new(
        &contract.mint_url,
        vec![crate::wallet::cashu::Proof {
            id: "0011223344556677".into(),
            amount: 8,
            secret: "public-disposable-legacy-test-proof".into(),
            c: point,
        }],
    )
    .serialize()
    .unwrap();
    journal.record_token(&contract, &token).await.unwrap();
    journal
        .record_incoming_token(&contract, &token)
        .await
        .unwrap();
    journal.record_settlement(&contract, 7).await.unwrap();
    let receipt = journal.issue_receipt(&contract).await.unwrap();
    journal.record_receipt(&contract, &receipt).await.unwrap();
    contract
}
fn snapshot(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(root.join("content-purchases"))
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            (
                path.file_name().unwrap().to_str().unwrap().to_owned(),
                std::fs::read(path).unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn legacy_paid_lease_inspection_is_read_only_and_never_invents_publication_history() {
    let root = tempfile::tempdir().unwrap();
    let envelope = envelope();
    let selected = publication(&envelope, None, 7);
    let journal = Journal::open(root.path()).await.unwrap();
    let contract = settled(&journal, &envelope).await;
    let before = snapshot(root.path());
    drop(journal);
    for _ in 0..2 {
        let journal = Journal::inspect(root.path()).await.unwrap().unwrap();
        let (receipt, duration) = journal
            .original_settled_rental(&contract, &selected)
            .await
            .unwrap();
        assert_eq!(duration, 3600);
        assert_eq!(receipt.contract_hash, contract.context_hash().unwrap());
        assert_eq!(
            journal.buyer(&contract.id).await.unwrap().unwrap().phase,
            BuyerPhase::ReceiptSaved
        );
        assert!(journal
            .check_rental_publication(&contract.id, &selected)
            .await
            .is_err());
        assert_eq!(snapshot(root.path()), before);
    }
    assert!(!root.path().join("wallet").exists());
}

#[tokio::test]
async fn original_receipt_recovery_rejects_changed_terms_bad_signature_and_unsettled_state() {
    let root = tempfile::tempdir().unwrap();
    let envelope = envelope();
    let selected = publication(&envelope, None, 7);
    let journal = Journal::open(root.path()).await.unwrap();
    let contract = envelope.contract().unwrap();
    journal
        .save_protocol_envelope("buyer", &envelope)
        .await
        .unwrap();
    journal.prepare_buyer(&contract, 1100).await.unwrap();
    let pending = snapshot(root.path());
    assert!(journal
        .original_settled_rental(&contract, &selected)
        .await
        .is_err());
    assert_eq!(snapshot(root.path()), pending);
    settled(&journal, &envelope).await;
    let before = snapshot(root.path());
    for (field, value) in [
        ("priceSats", 8.into()),
        ("viewingSeconds", 3601.into()),
        ("sha256", "ef".repeat(32).into()),
        ("contentId", "registered_other".into()),
        (
            "nodeDid",
            crate::identity::did_key_from_pubkey_hex(&"03".repeat(32))
                .unwrap()
                .into(),
        ),
    ] {
        let changed = publication(&envelope, Some((field, value)), 7);
        assert!(
            journal
                .original_settled_rental(&contract, &changed)
                .await
                .is_err(),
            "{field}"
        );
        assert_eq!(snapshot(root.path()), before);
    }
    let mut tampered = serde_json::to_value(&selected).unwrap();
    tampered["content"] = "changed".into();
    assert!(journal
        .original_settled_rental(&contract, &serde_json::from_value(tampered).unwrap())
        .await
        .is_err());
    assert_eq!(snapshot(root.path()), before);
}

#[tokio::test]
async fn stored_publication_and_corrupt_originals_never_fall_back_to_receipt_only_recovery() {
    let root = tempfile::tempdir().unwrap();
    let envelope = envelope();
    let selected = publication(&envelope, None, 7);
    let journal = Journal::open(root.path()).await.unwrap();
    let contract = settled(&journal, &envelope).await;
    journal
        .retain_rental_publication(&contract.id, &selected)
        .await
        .unwrap();
    journal
        .original_settled_rental(&contract, &selected)
        .await
        .unwrap();
    let before = snapshot(root.path());
    let foreign = publication(&envelope, None, 8);
    assert!(journal
        .original_settled_rental(&contract, &foreign)
        .await
        .is_err());
    assert_eq!(snapshot(root.path()), before);
    let path = journal.path("rental-publication", &contract.id).unwrap();
    fs::write(&path, b"corrupt-original").await.unwrap();
    assert!(journal
        .original_settled_rental(&contract, &selected)
        .await
        .is_err());
    assert_eq!(fs::read(&path).await.unwrap(), b"corrupt-original");
    fs::write(
        &path,
        before[path.file_name().unwrap().to_str().unwrap()].clone(),
    )
    .await
    .unwrap();
    let path = journal.path("envelope-buyer", &contract.id).unwrap();
    fs::write(&path, b"corrupt-envelope").await.unwrap();
    assert!(journal
        .original_settled_rental(&contract, &selected)
        .await
        .is_err());
    assert_eq!(fs::read(&path).await.unwrap(), b"corrupt-envelope");
}

struct NoNewPayment(String);
impl caller::PurchaseTransport for NoNewPayment {
    fn seller_did(&self) -> &str {
        &self.0
    }
    fn seller_onion(&self) -> &str {
        "fixture.onion"
    }
    async fn prepare_offer(
        &self,
        _: &str,
        _: Option<&caller::ExpectedRental>,
    ) -> Result<Option<(u64, u64)>> {
        panic!("unexpected preparation")
    }
    async fn offer(&self, _: &str, _: &str) -> Result<protocol::Offer> {
        panic!("unexpected new offer")
    }
    async fn accept(&self, _: &protocol::Envelope) -> Result<protocol::Accepted> {
        panic!("unexpected acceptance")
    }
    async fn status(&self, _: &protocol::Envelope) -> Result<protocol::SellerStatus> {
        panic!("unexpected payment recovery")
    }
    async fn cancel(&self, _: &protocol::Envelope) -> Result<protocol::Cancelled> {
        panic!("unexpected cancellation")
    }
    async fn settle(&self, _: &protocol::Settlement) -> Result<Receipt> {
        panic!("unexpected settlement")
    }
}

#[tokio::test]
async fn legacy_receipt_does_not_bypass_new_spend_gate_and_active_original_cannot_be_retired() {
    let root = tempfile::tempdir().unwrap();
    let envelope = envelope();
    let selected = publication(&envelope, None, 7);
    let journal = Journal::open(root.path()).await.unwrap();
    let contract = settled(&journal, &envelope).await;
    let (_, duration) = journal
        .original_settled_rental(&contract, &selected)
        .await
        .unwrap();
    let before = snapshot(root.path());
    for (start, end, now) in [(0, 3600, 4000), (2000, 5601, 5601), (2000, 5600, 5599)] {
        assert!(journal
            .record_rental_expiry(&contract, start, end, duration, now)
            .await
            .is_err());
        assert_eq!(snapshot(root.path()), before);
    }
    drop(journal);
    let mut expected = selected.selection("cashu").unwrap();
    expected.publication = Some(selected.clone());
    let result = caller::purchase_bound(
        root.path(),
        &contract.buyer_did,
        &contract.content_id,
        None,
        8,
        None,
        &NoNewPayment(contract.seller_did.clone()),
        Some(&expected),
    )
    .await;
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("legacy original entered new-spend path"),
    };
    assert!(error
        .to_string()
        .contains("Original signed publication missing"));
    assert_eq!(snapshot(root.path()), before);
    assert!(!root.path().join("wallet").exists());
    let journal = Journal::open(root.path()).await.unwrap();
    let retired = journal
        .record_rental_expiry(&contract, 2000, 5600, duration, 5600)
        .await
        .unwrap();
    assert_eq!(retired.phase, BuyerPhase::Delivered);
    assert!(retired.receipt().is_some());
    assert!(journal
        .check_rental_publication(&contract.id, &selected)
        .await
        .is_err());
    assert!(journal
        .protocol_envelope("buyer", &contract.id)
        .await
        .unwrap()
        .is_some());
}
