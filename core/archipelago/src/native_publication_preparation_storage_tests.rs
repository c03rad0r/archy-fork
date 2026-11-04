use super::*;
use crate::content_lightning::{Binding, Invoice, InvoiceNode, Journal};

#[path = "native_publication_reservation_tests.rs"]
mod reservation_tests;

fn authenticated(
    f: &Fixture,
    request: &preparation::PublishedPreparationRequest,
) -> preparation::AuthenticatedPreparation {
    let path = preparation::preparation_path(request.binding()).unwrap();
    let bytes = serde_json::to_vec(request).unwrap();
    let headers = preparation_headers(f, &f.buyer, &bytes, &path);
    preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000,
    )
    .unwrap()
}
fn info() -> serde_json::Value {
    serde_json::json!({"chains":[{"chain":"bitcoin","network":"regtest"}]})
}
fn marker(f: &Fixture) -> std::path::PathBuf {
    f._root.path().join("content-lightning").join(format!(
        "published-preparation-{}.json",
        f.request.binding.id
    ))
}
// Model a persisted cut state, not a process-kill/power-loss acceptance test.
// Edit the actual nested envelope and recompute its checksum, preserving the
// historical malformed-fixture failure rather than repeating that mistake.
fn rewrite_payload(path: &std::path::Path, change: impl FnOnce(&mut serde_json::Value)) {
    let mut envelope: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut payload: serde_json::Value =
        serde_json::from_str(envelope["payload"].as_str().unwrap()).unwrap();
    change(&mut payload);
    let payload = serde_json::to_string(&payload).unwrap();
    envelope["checksum"] = serde_json::json!(hex::encode(Sha256::digest(payload.as_bytes())));
    envelope["payload"] = serde_json::json!(payload);
    std::fs::write(path, serde_json::to_vec(&envelope).unwrap()).unwrap();
}

#[tokio::test]
async fn preparation_reopens_same_hash_without_requiring_live_native_info() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let auth = authenticated(&f, &request);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    let original = journal.prepare_published_seller(&auth, &info()).unwrap();
    assert!(journal
        .has_published_preparation(request.binding())
        .unwrap());
    drop(journal);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    let recovered = journal
        .prepare_published_seller(&auth, &serde_json::Value::Null)
        .unwrap();
    assert_eq!(original.payment_hash, recovered.payment_hash);
    assert_eq!(original.state, recovered.state);
    let changed = preparation::PublishedPreparationRequest::new(
        request.binding().clone(),
        request.network().into(),
        "f".repeat(64),
    )
    .unwrap();
    assert_ne!(
        request.publication_event_id(),
        changed.publication_event_id()
    );
    assert!(journal
        .prepare_published_seller(&authenticated(&f, &changed), &info())
        .is_err());
    assert_eq!(
        journal
            .seller(request.binding())
            .unwrap()
            .unwrap()
            .payment_hash,
        original.payment_hash
    );
}

#[tokio::test]
async fn legacy_preparation_cannot_be_upgraded_to_publication_preparation() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    let old = journal
        .prepare_seller_rental_network(request.binding(), request.network(), &info())
        .unwrap();
    assert!(journal
        .prepare_published_seller(&authenticated(&f, &request), &info())
        .is_err());
    assert!(!marker(&f).exists());
    assert_eq!(
        journal
            .seller(request.binding())
            .unwrap()
            .unwrap()
            .payment_hash,
        old.payment_hash
    );
}

#[tokio::test]
async fn pending_preparation_resumes_original_but_never_replaces_missing_committed_seller() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let auth = authenticated(&f, &request);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    let original = journal.prepare_published_seller(&auth, &info()).unwrap();
    drop(journal);
    rewrite_payload(&marker(&f), |p| {
        p["state"] = serde_json::json!({"phase":"pending"})
    });
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    assert_eq!(
        journal
            .prepare_published_seller(&auth, &info())
            .unwrap()
            .payment_hash,
        original.payment_hash
    );
    drop(journal);
    rewrite_payload(&marker(&f), |p| {
        p["state"] = serde_json::json!({"phase":"pending"})
    });
    let seller = f
        ._root
        .path()
        .join("content-lightning")
        .join(format!("seller-{}.json", request.binding().id));
    std::fs::remove_file(&seller).unwrap();
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    assert!(journal.prepare_published_seller(&auth, &info()).is_err());
    assert!(
        !seller.exists(),
        "committed missing secret must not be regenerated"
    );
}

struct NoProviderCalls;
impl InvoiceNode for NoProviderCalls {
    async fn prepare_creation(&self) -> anyhow::Result<()> {
        panic!("unexpected provider preflight")
    }
    async fn lookup(&self, _: &str) -> anyhow::Result<Option<Invoice>> {
        panic!("unexpected lookup")
    }
    async fn add(&self, _: &Binding, _: &str) -> anyhow::Result<()> {
        panic!("unexpected AddInvoice")
    }
    async fn cancel(&self, _: &str) -> anyhow::Result<()> {
        panic!("unexpected cancel")
    }
}
#[tokio::test]
async fn publication_preparation_refuses_legacy_validator_and_driver_before_provider_calls() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    let original = journal
        .prepare_published_seller(&authenticated(&f, &request), &info())
        .unwrap();
    let legacy: crate::lightning_rental_protocol::CreationRequest =
        serde_json::from_value(serde_json::json!({
            "version":1, "binding":request.binding(), "network":request.network(),
            "prepared_payment_hash":original.payment_hash
        }))
        .unwrap();
    let error = crate::lightning_rental_protocol::validate_original_creation(
        &journal,
        f._root.path(),
        &f.seller,
        &f.buyer.did_key().unwrap(),
        &legacy,
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("cannot use legacy creation"));
    let error = crate::content_lightning::drive_with_creation_check(
        &journal,
        request.binding(),
        &NoProviderCalls,
        false,
        || panic!("legacy callback must not authorize v2"),
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("live v2 creation token"));
}

#[tokio::test]
async fn preparation_marker_rejects_unknown_pending_fields_and_changed_request_commitment() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let auth = authenticated(&f, &request);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    journal.prepare_published_seller(&auth, &info()).unwrap();
    let original = std::fs::read(marker(&f)).unwrap();
    rewrite_payload(&marker(&f), |p| {
        p["state"] = serde_json::json!({"phase":"pending","dispatch":true})
    });
    assert!(journal
        .has_published_preparation(request.binding())
        .is_err());
    assert!(journal.prepare_published_seller(&auth, &info()).is_err());
    std::fs::write(marker(&f), original).unwrap();
    rewrite_payload(&marker(&f), |p| {
        let changed = serde_json::json!("f".repeat(64));
        assert_ne!(p["request"]["publication_event_id"], changed);
        p["request"]["publication_event_id"] = changed;
    });
    assert!(journal
        .has_published_preparation(request.binding())
        .is_err());
    assert!(journal.prepare_published_seller(&auth, &info()).is_err());
}
