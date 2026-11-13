use super::*;
use std::{path::Path, sync::Arc, time::Duration};

#[tokio::test]
async fn external_receive_invoice_allows_cashu_without_changing_original_journal() {
    let root = tempfile::tempdir().unwrap();
    crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
        .await
        .unwrap();
    let buyer = crate::identity::did_key_from_pubkey_hex(&hex::encode([1; 32])).unwrap();
    let seller = crate::identity::did_key_from_pubkey_hex(&hex::encode([2; 32])).unwrap();
    let binding = Binding {
        id: uuid::Uuid::new_v4().to_string(),
        buyer_did: buyer.clone(),
        seller_did: seller.clone(),
        content_id: "cloud_external_cashu_fixture".into(),
        price_sats: 600,
        rental: None,
    };
    let original = BuyerRecord {
        binding: binding.clone(),
        seller_onion: format!("{}.onion", "a".repeat(56)),
        external_exposure: true,
        native_retired: false,
        native_replacement: None,
        native_dispatched: false,
        native_result: None,
        last: Some(Status {
            binding: binding.clone(),
            payment_hash: "ab".repeat(32),
            bolt11: Some("lnbc-external-receive".into()),
            state: Phase::Issued,
            can_switch_method: false,
            source: None,
        }),
    };
    let journal = Journal::open(root.path()).await.unwrap();
    journal.save_buyer(&original).unwrap();
    drop(journal);
    let api = handler(root.path()).await;
    tokio::time::timeout(
        Duration::from_secs(5),
        api.rpc_handler()
            .ensure_invoice_allows_cashu_rail(&buyer, &seller, &binding.content_id),
    )
    .await
    .unwrap()
    .unwrap();
    let journal = Journal::open(root.path()).await.unwrap();
    let saved = journal
        .buyer_for(&buyer, &seller, &binding.content_id)
        .unwrap()
        .unwrap();
    assert!(unpaid_external_invoice_allows_cashu(&saved));
    assert_eq!(
        journal.buyer(&binding.id).unwrap().unwrap().last,
        original.last
    );
    let mut sent = saved.clone();
    sent.native_dispatched = true;
    assert!(!unpaid_external_invoice_allows_cashu(&sent));
    journal.save_buyer(&sent).unwrap();
    drop(journal);
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        api.rpc_handler()
            .ensure_invoice_allows_cashu_rail(&buyer, &seller, &binding.content_id),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(error.to_string().contains("externally payable invoice"));
    let mut unknown = saved.clone();
    unknown.last = None;
    assert!(!unpaid_external_invoice_allows_cashu(&unknown));
    let mut settled = saved.clone();
    settled.last.as_mut().unwrap().state = Phase::Settled;
    assert!(!unpaid_external_invoice_allows_cashu(&settled));
    let mut canceled = saved.clone();
    canceled.last.as_mut().unwrap().state = Phase::CanceledUnpaid;
    assert!(!unpaid_external_invoice_allows_cashu(&canceled));
    let mut retired = saved.clone();
    retired.native_retired = true;
    assert!(!unpaid_external_invoice_allows_cashu(&retired));
}

async fn handler(root: &Path) -> crate::api::handler::ApiHandler {
    let mut config = crate::config::Config::default();
    config.data_dir = root.to_owned();
    config.dev_mode = false;
    crate::api::handler::ApiHandler::new(
        config,
        Arc::new(crate::state::StateManager::new()),
        Arc::new(crate::monitoring::MetricsStore::new()),
        None,
        None,
    )
    .await
    .unwrap()
}

async fn saved(root: &Path, phase: Phase, foreign: bool) -> BuyerRecord {
    let identity = crate::identity::NodeIdentity::load_existing(&root.join("identity"))
        .await
        .unwrap();
    let binding = Binding {
        id: uuid::Uuid::new_v4().to_string(),
        buyer_did: if foreign {
            crate::identity::did_key_from_pubkey_hex(&hex::encode([1; 32])).unwrap()
        } else {
            identity.did_key().unwrap()
        },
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
    };
    let record = BuyerRecord {
        binding: binding.clone(),
        seller_onion: "unavailable.onion".into(),
        external_exposure: false,
        native_retired: false,
        native_replacement: None,
        native_dispatched: false,
        native_result: None,
        // Trusted-cache projection fixture, not invoice/payment qualification.
        last: Some(Status {
            binding,
            payment_hash: "ef".repeat(32),
            bolt11: Some("private-original-not-for-browser".into()),
            can_switch_method: phase == Phase::CanceledUnpaid,
            state: phase,
            source: None,
        }),
    };
    Journal::open(root)
        .await
        .unwrap()
        .save_buyer(&record)
        .unwrap();
    record
}

fn params(record: &BuyerRecord) -> serde_json::Value {
    serde_json::json!({"onion":record.seller_onion,"content_id":record.binding.content_id,
        "operation_id":record.binding.id,"external_exposure":true})
}

#[tokio::test]
async fn explicit_terminal_rental_lookup_is_offline_owned_and_does_not_expose_invoice() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = tempfile::tempdir().unwrap();
        let handler = handler(root.path()).await;
        for phase in [Phase::Settled, Phase::CanceledUnpaid] {
            let record = saved(root.path(), phase.clone(), false).await;
            let file = root
                .path()
                .join("content-lightning")
                .join(format!("buyer-{}.json", record.binding.id));
            let before = std::fs::read(&file).unwrap();
            let view = handler
                .rpc_handler()
                .handle_lightning_operation(Some(params(&record)), "lookup")
                .await
                .unwrap();
            assert_eq!(view["attempt"]["operation_id"], record.binding.id);
            assert_eq!(
                view["attempt"]["status"]["state"],
                serde_json::to_value(phase).unwrap()
            );
            assert!(view["attempt"]["status"]["bolt11"].is_null());
            assert_eq!(view["attempt"]["external_exposure"], false);
            assert_eq!(std::fs::read(&file).unwrap(), before);
            let mut changed = params(&record);
            changed["onion"] = serde_json::json!("replacement.onion");
            assert!(handler
                .rpc_handler()
                .handle_lightning_operation(Some(changed), "lookup")
                .await
                .is_err());
        }
        let foreign = saved(root.path(), Phase::Settled, true).await;
        let error = handler
            .rpc_handler()
            .handle_lightning_operation(Some(params(&foreign)), "lookup")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("buyer identity changed"));
        assert!(!root.path().join("content-entitlements").exists());
    })
    .await
    .expect("bounded offline original lookup");
}

#[tokio::test]
async fn pending_rental_refresh_releases_admission_and_journal_before_exchange() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let root = tempfile::tempdir().unwrap();
        let handler = handler(root.path()).await;
        let record = saved(root.path(), Phase::Issued, false).await;
        let binding = record.binding.clone();
        let data = root.path().to_owned();
        let view = handler
            .rpc_handler()
            .lookup_registered_rental_original_with_refresh(record, async move {
                let _admission = crate::content_payment_admission::lock(
                    &data,
                    &binding.buyer_did,
                    &binding.seller_did,
                    &binding.content_id,
                )
                .await?;
                let journal = Journal::open(&data).await?;
                let current = journal
                    .buyer(&binding.id)?
                    .context("Original fixture missing")?;
                anyhow::ensure!(
                    !current.native_dispatched && !current.external_exposure,
                    "Lookup dispatched payment or exposure"
                );
                Ok(current.last.context("Original fixture status missing")?)
            })
            .await
            .unwrap();
        assert_eq!(view["attempt"]["status"]["state"], "issued");
        assert!(view["attempt"]["status"]["bolt11"].is_null());
        assert!(!root.path().join("content-entitlements").exists());
    })
    .await
    .expect("lookup must release both locks before peer work");
}
