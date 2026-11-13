//! Isolated regtest full journal/codec/dispatch composition. Provider effects
//! are counted fixtures; HTTP uses isolated loopback only, no installed wallet,
//! real funds or app data.
use super::*;
use crate::content_lightning::{
    self as ln, checkout, published_reservation::ReservationOutcome, Journal,
};
use std::{
    str::FromStr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

fn payee() -> String {
    bitcoin::secp256k1::PublicKey::from_secret_key(
        &bitcoin::secp256k1::Secp256k1::new(),
        &bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap(),
    )
    .to_string()
}
fn info() -> serde_json::Value {
    serde_json::json!({"identity_pubkey":payee(),"chains":[{"chain":"bitcoin","network":"regtest"}]})
}
fn bolt(hash: &str, amount: u64, currency: lightning_invoice::Currency, key: u8) -> String {
    lightning_invoice::InvoiceBuilder::new(currency)
        .description("isolated fixture".into())
        .payment_hash(bitcoin::hashes::sha256::Hash::from_str(hash).unwrap())
        .payment_secret(lightning_invoice::PaymentSecret([42; 32]))
        .amount_milli_satoshis(amount * 1000)
        .duration_since_epoch(std::time::Duration::from_secs(1000))
        .expiry_time(std::time::Duration::from_secs(3600))
        .min_final_cltv_expiry_delta(144)
        .build_signed(|m| {
            bitcoin::secp256k1::Secp256k1::new().sign_ecdsa_recoverable(
                m,
                &bitcoin::secp256k1::SecretKey::from_slice(&[key; 32]).unwrap(),
            )
        })
        .unwrap()
        .to_string()
}
struct InvoiceNode {
    adds: AtomicUsize,
    value: Mutex<Option<ln::Invoice>>,
}
impl InvoiceNode {
    fn new() -> Self {
        Self {
            adds: AtomicUsize::new(0),
            value: Mutex::new(None),
        }
    }
}
impl ln::InvoiceNode for InvoiceNode {
    async fn prepare_creation(&self) -> Result<()> {
        Ok(())
    }
    async fn add(&self, binding: &Binding, preimage: &str) -> Result<()> {
        self.adds.fetch_add(1, Ordering::SeqCst);
        let hash = hex::encode(Sha256::digest(hex::decode(preimage)?));
        *self.value.lock().unwrap() = Some(ln::Invoice {
            payment_hash: hash.clone(),
            bolt11: bolt(
                &hash,
                binding.price_sats,
                lightning_invoice::Currency::Regtest,
                7,
            ),
            price_sats: binding.price_sats,
            state: "OPEN".into(),
            paid_sats: Some(0),
            paid_msats: Some(0),
            settle_date: None,
        });
        anyhow::bail!("lost seller invoice response after commit")
    }
    async fn lookup(&self, hash: &str) -> Result<Option<ln::Invoice>> {
        let value = self.value.lock().unwrap().clone();
        anyhow::ensure!(
            value.as_ref().is_none_or(|v| v.payment_hash == hash),
            "Wrong original hash"
        );
        Ok(value)
    }
    async fn cancel(&self, _: &str) -> Result<()> {
        anyhow::bail!("No cancellation in checkout fixture")
    }
}
struct Payer {
    sends: Arc<AtomicUsize>,
    lookups: AtomicUsize,
}
struct Prepared(Arc<AtomicUsize>);
impl ln::PreparedPayment for Prepared {
    async fn execute(self) -> Result<serde_json::Value> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("payment result lost")
    }
}
impl ln::NativeInvoiceNode for Payer {
    type Prepared = Prepared;
    async fn prepare(&self, _: &str, _: &str, _: u64) -> Result<Prepared> {
        Ok(Prepared(self.sends.clone()))
    }
    async fn lookup_payment(&self, _: &str) -> Result<serde_json::Value> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({"status":"unknown"}))
    }
}

async fn prepared() -> (
    Fixture,
    Journal,
    AuthenticatedCreation,
    SignedAdmissionRequest,
    NodeIdentity,
    serde_json::Value,
) {
    prepared_receiver(false).await
}

async fn prepared_receiver(
    cashu: bool,
) -> (
    Fixture,
    Journal,
    AuthenticatedCreation,
    SignedAdmissionRequest,
    NodeIdentity,
    serde_json::Value,
) {
    let (mut f, _, bytes) = published_response(42, vec![]).await;
    let mut result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let mut node_info = info();
    if cashu {
        f.request.network = "mainnet".into();
        node_info["chains"][0]["network"] = "mainnet".into();
    }
    let service = NodeIdentity::load_or_create(&f._root.path().join("service"))
        .await
        .unwrap();
    let p = preparation::PublishedPreparationRequest::new(
        f.request.binding.clone(),
        f.request.network.clone(),
        f.request.publication_event_id.clone(),
    )
    .unwrap();
    let path = preparation::preparation_path(p.binding()).unwrap();
    let bytes = serde_json::to_vec(&p).unwrap();
    let signed = crate::content_auth::sign_request(
        &f.buyer,
        &f.pin.node_did,
        &hyper::Method::POST,
        &path,
        &bytes,
        1000,
    )
    .unwrap();
    let mut headers = hyper::HeaderMap::new();
    headers.insert(crate::content_auth::REQUEST_HEADER, signed.parse().unwrap());
    let auth = preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000,
    )
    .unwrap();
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    journal
        .pin_checkout_seller(&f.request.binding, &node_info, &service.pubkey_hex())
        .unwrap();
    f.request.prepared_payment_hash = journal
        .prepare_published_seller_receiver(
            &auth,
            &node_info,
            if cashu {
                Some(cashu_pin(&f.request.binding))
            } else {
                None
            },
        )
        .unwrap()
        .payment_hash;
    let original = f.authenticated();
    result["admission"]["bindingSha256"] = f.request.commitment().unwrap().into();
    let proof = f
        .intent()
        .sign(Action::Admit, 1000, [7; 32], &f.pin, &f.seller)
        .unwrap();
    (f, journal, original, proof, service, result)
}

// Faithful POST-admit boundary: Nest returns 201 for admission and replay.
// A truncated response models commit followed by lost reply, not a fresh retry.
async fn admission_http(
    status: u16,
    body: Vec<u8>,
    request: Vec<u8>,
    truncate: bool,
) -> Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let expected = request.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        let header_end = loop {
            let mut buffer = [0; 4096];
            let n = stream.read(&mut buffer).await.unwrap();
            assert!(n > 0);
            received.extend_from_slice(&buffer[..n]);
            if let Some(end) = received.windows(4).position(|v| v == b"\r\n\r\n") {
                if received.len() >= end + 4 + expected.len() {
                    break end + 4;
                }
            }
        };
        let header = String::from_utf8_lossy(&received[..header_end]);
        assert!(header.starts_with(&format!("POST {} HTTP/1.1\r\n", Action::Admit.path())));
        assert_eq!(&received[header_end..], expected.as_slice());
        let response = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        stream.write_all(response.as_bytes()).await.unwrap();
        stream
            .write_all(if truncate {
                &body[..body.len() / 2]
            } else {
                &body
            })
            .await
            .unwrap();
        stream.shutdown().await.unwrap();
    });
    let config: crate::native_rental_admission_client::AdmissionConfig =
        serde_json::from_value(serde_json::json!({
            "version":1,"node_did":"fixture","app_audience":"fixture",
            "base_url":format!("http://{address}/"),"service_public_key":"ab".repeat(32)
        }))?;
    let result = config.admit(&request).await;
    server.await?;
    result
}

#[tokio::test]
async fn admission_http_201_verifies_signed_body_and_rejects_other_success_or_tampering() {
    let (f, mut journal, original, proof, service, result) = prepared().await;
    let node = InvoiceNode::new();
    let request = serde_json::to_vec(&proof).unwrap();
    let body = fixture_signed_reply(
        &result,
        &proof.request_commitment(&f.pin, &f.seller).unwrap(),
        &service,
    );
    for status in [200, 202, 204] {
        assert!(
            admission_http(status, body.clone(), request.clone(), false)
                .await
                .is_err(),
            "{status}"
        );
    }
    // HTTP success alone is not evidence: validate exactly as the producer does.
    let mut tampered: serde_json::Value = serde_json::from_slice(&body).unwrap();
    tampered["signature"] = serde_json::json!("00".repeat(64));
    let bytes = admission_http(
        201,
        serde_json::to_vec(&tampered).unwrap(),
        request.clone(),
        false,
    )
    .await
    .unwrap();
    assert!(response::verify_signed_response(
        &bytes,
        &proof,
        &f.pin,
        &f.seller,
        &service.pubkey_hex(),
        1001
    )
    .is_err());
    let ReservationOutcome::Fresh(live) = journal
        .reserve_published_admission(
            &original,
            &proof,
            &f.pin,
            &f.seller,
            &service.pubkey_hex(),
            1000,
        )
        .unwrap()
    else {
        panic!()
    };
    let bytes = admission_http(201, body, request, false).await.unwrap();
    let evidence = response::verify_signed_response(
        &bytes,
        &proof,
        &f.pin,
        &f.seller,
        &service.pubkey_hex(),
        1001,
    )
    .unwrap()
    .unwrap();
    journal
        .dispatch_published_invoice(&original, live, &evidence, &node, || Ok(()), 1001)
        .await
        .unwrap();
    assert_eq!(node.adds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn admission_http_lost_201_body_remains_original_only_after_restart() {
    let (f, mut journal, original, proof, service, result) = prepared().await;
    let node = InvoiceNode::new();
    let ReservationOutcome::Fresh(live) = journal
        .reserve_published_admission(
            &original,
            &proof,
            &f.pin,
            &f.seller,
            &service.pubkey_hex(),
            1000,
        )
        .unwrap()
    else {
        panic!()
    };
    let body = fixture_signed_reply(
        &result,
        &proof.request_commitment(&f.pin, &f.seller).unwrap(),
        &service,
    );
    assert!(
        admission_http(201, body, serde_json::to_vec(&proof).unwrap(), true)
            .await
            .is_err()
    );
    drop(live);
    drop(journal);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    assert!(matches!(
        journal
            .reserve_published_admission(
                &original,
                &proof,
                &f.pin,
                &f.seller,
                &service.pubkey_hex(),
                1002
            )
            .unwrap(),
        ReservationOutcome::RecoveryOnly
    ));
    assert_eq!(
        journal.seller(&f.request.binding).unwrap().unwrap().phase,
        ln::Phase::Prepared
    );
    assert_eq!(node.adds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn authorized_creation_lost_invoice_reply_restart_unknown_payment_and_original_settlement() {
    let (f, mut journal, original, proof, service, result) = prepared().await;
    let node = InvoiceNode::new();
    let ReservationOutcome::Fresh(live) = journal
        .reserve_published_admission(
            &original,
            &proof,
            &f.pin,
            &f.seller,
            &service.pubkey_hex(),
            1000,
        )
        .unwrap()
    else {
        panic!()
    };
    let response = fixture_signed_reply(
        &result,
        &proof.request_commitment(&f.pin, &f.seller).unwrap(),
        &service,
    );
    let evidence = response::verify_signed_response(
        &response,
        &proof,
        &f.pin,
        &f.seller,
        &service.pubkey_hex(),
        1001,
    )
    .unwrap()
    .unwrap();
    let issued = journal
        .dispatch_published_invoice(&original, live, &evidence, &node, || Ok(()), 1001)
        .await
        .unwrap();
    assert_eq!(issued.state, ln::Phase::Issued);
    assert_eq!(node.adds.load(Ordering::SeqCst), 1);
    drop(journal);
    let mut journal = Journal::open(f._root.path()).await.unwrap();
    // Dispatched history cannot qualify another live token; recovery looks up
    // the hash committed before the one lost Add response.
    assert!(matches!(
        journal
            .reserve_published_admission(
                &original,
                &proof,
                &f.pin,
                &f.seller,
                &service.pubkey_hex(),
                1002
            )
            .unwrap(),
        ReservationOutcome::RecoveryOnly
    ));
    assert_eq!(
        ln::recover_invoice(&journal, &f.request.binding, &node)
            .await
            .unwrap()
            .payment_hash,
        issued.payment_hash
    );
    assert_eq!(node.adds.load(Ordering::SeqCst), 1);
    let publication = serde_json::from_value(result["admission"]["publication"].clone()).unwrap();
    let selection = checkout::BuyerSelection {
        external: false,
        publication,
        metadata: checkout::Metadata {
            cashu_receive: false,
            receipt: f.receipt.clone(),
            network: "regtest".into(),
            payee: payee(),
        },
        binding: f.request.binding.clone(),
        fee_limit_sats: 3,
        payer: payee(),
    };
    journal.retain_checkout_buyer(&selection).unwrap();
    journal
        .prepare_buyer_rental_native_network(
            &ln::BuyerRecord {
                binding: f.request.binding.clone(),
                seller_onion: "fixture.onion".into(),
                external_exposure: false,
                native_retired: false,
                native_replacement: None,
                native_dispatched: false,
                native_result: None,
                last: None,
            },
            &info(),
        )
        .unwrap();
    let response = crate::lightning_rental_protocol::producer_response(
        &journal,
        &f.request.binding,
        &f.request.binding.buyer_did,
        &f.request.binding.seller_did,
    )
    .unwrap();
    crate::lightning_rental_protocol::accept_response(
        &journal,
        &f.request.binding,
        &f.request.binding.seller_did,
        lightning_invoice::Currency::Regtest,
        response,
    )
    .unwrap();
    let buyer = journal.buyer(&f.request.binding.id).unwrap().unwrap();
    let consent = checkout::consent_hash(&selection, &buyer).unwrap();
    let payer = Payer {
        sends: Arc::new(AtomicUsize::new(0)),
        lookups: AtomicUsize::new(0),
    };
    drop(journal);
    assert!(
        checkout::pay(f._root.path(), &f.request.binding.id, None, &payer, 1001)
            .await
            .is_err()
    );
    assert_eq!(payer.sends.load(Ordering::SeqCst), 0);
    assert!(checkout::pay(
        f._root.path(),
        &f.request.binding.id,
        Some("foreign"),
        &payer,
        1001
    )
    .await
    .is_err());
    assert!(checkout::pay(
        f._root.path(),
        &f.request.binding.id,
        Some(&consent),
        &payer,
        1001
    )
    .await
    .is_err());
    assert_eq!(payer.sends.load(Ordering::SeqCst), 1);
    for _ in 0..3 {
        assert_eq!(
            checkout::pay(
                f._root.path(),
                &f.request.binding.id,
                Some(&consent),
                &payer,
                1002
            )
            .await
            .unwrap()["status"],
            "unknown"
        );
    }
    assert_eq!(payer.sends.load(Ordering::SeqCst), 1);
    assert_eq!(payer.lookups.load(Ordering::SeqCst), 3);
    let journal = Journal::open(f._root.path()).await.unwrap();
    assert!(journal
        .buyer_rental_authority(&f.request.binding)
        .unwrap()
        .is_none());
    let mut invoice = node.value.lock().unwrap();
    let paid = invoice.as_mut().unwrap();
    paid.state = "SETTLED".into();
    paid.paid_sats = Some(42);
    paid.paid_msats = Some(42000);
    drop(invoice);
    ln::recover_invoice(&journal, &f.request.binding, &node)
        .await
        .unwrap();
    let response = crate::lightning_rental_protocol::producer_response(
        &journal,
        &f.request.binding,
        &f.request.binding.buyer_did,
        &f.request.binding.seller_did,
    )
    .unwrap();
    crate::lightning_rental_protocol::accept_response(
        &journal,
        &f.request.binding,
        &f.request.binding.seller_did,
        lightning_invoice::Currency::Regtest,
        response,
    )
    .unwrap();
    assert!(journal
        .buyer_rental_authority(&f.request.binding)
        .unwrap()
        .is_some());
    assert_eq!(node.adds.load(Ordering::SeqCst), 1);
    assert_eq!(payer.sends.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn resource_refusal_or_lost_admission_cannot_be_replayed_into_invoice_creation() {
    for lose_reply in [false, true] {
        let (f, mut journal, original, proof, service, result) = prepared().await;
        let node = InvoiceNode::new();
        let ReservationOutcome::Fresh(live) = journal
            .reserve_published_admission(
                &original,
                &proof,
                &f.pin,
                &f.seller,
                &service.pubkey_hex(),
                1000,
            )
            .unwrap()
        else {
            panic!()
        };
        if lose_reply {
            drop(live);
        } else {
            let response = fixture_signed_reply(
                &result,
                &proof.request_commitment(&f.pin, &f.seller).unwrap(),
                &service,
            );
            let evidence = response::verify_signed_response(
                &response,
                &proof,
                &f.pin,
                &f.seller,
                &service.pubkey_hex(),
                1001,
            )
            .unwrap()
            .unwrap();
            assert!(journal
                .dispatch_published_invoice(
                    &original,
                    live,
                    &evidence,
                    &node,
                    || anyhow::bail!("capacity/readiness refused"),
                    1001
                )
                .await
                .is_err());
        }
        drop(journal);
        let mut journal = Journal::open(f._root.path()).await.unwrap();
        assert!(matches!(
            journal
                .reserve_published_admission(
                    &original,
                    &proof,
                    &f.pin,
                    &f.seller,
                    &service.pubkey_hex(),
                    1002
                )
                .unwrap(),
            ReservationOutcome::RecoveryOnly
        ));
        assert_eq!(
            journal.seller(&f.request.binding).unwrap().unwrap().phase,
            ln::Phase::Prepared
        );
        assert_eq!(node.adds.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn invoice_checks_reject_wrong_network_amount_payee_and_expiry_without_payment() {
    let (f, journal, _, _, _, result) = prepared().await;
    let selection = checkout::BuyerSelection {
        external: false,
        publication: serde_json::from_value(result["admission"]["publication"].clone()).unwrap(),
        metadata: checkout::Metadata {
            cashu_receive: false,
            receipt: f.receipt.clone(),
            network: "regtest".into(),
            payee: payee(),
        },
        binding: f.request.binding.clone(),
        fee_limit_sats: 3,
        payer: payee(),
    };
    let mut buyer = ln::BuyerRecord {
        binding: f.request.binding.clone(),
        seller_onion: "fixture.onion".into(),
        external_exposure: false,
        native_retired: false,
        native_replacement: None,
        native_dispatched: false,
        native_result: None,
        last: Some(
            journal
                .seller(&f.request.binding)
                .unwrap()
                .unwrap()
                .status(),
        ),
    };
    let hash = buyer.last.as_ref().unwrap().payment_hash.clone();
    for (amount, network, key) in [
        (41, lightning_invoice::Currency::Regtest, 7),
        (42, lightning_invoice::Currency::Bitcoin, 7),
        (42, lightning_invoice::Currency::Regtest, 8),
    ] {
        buyer.last.as_mut().unwrap().bolt11 = Some(bolt(&hash, amount, network, key));
        assert!(checkout::validate_invoice(&selection, &buyer, Some(1001)).is_err());
    }
    buyer.last.as_mut().unwrap().bolt11 =
        Some(bolt(&hash, 42, lightning_invoice::Currency::Regtest, 7));
    checkout::validate_invoice(&selection, &buyer, Some(1001)).unwrap();
    assert!(checkout::validate_invoice(&selection, &buyer, Some(4600)).is_err());
    checkout::validate_invoice(&selection, &buyer, None).unwrap();
    buyer.external_exposure = true;
    assert!(checkout::validate_invoice(&selection, &buyer, None).is_err());
    let mut external = selection.clone();
    external.external = true;
    external.fee_limit_sats = 0;
    external.payer.clear();
    checkout::validate_invoice(&external, &buyer, Some(1001)).unwrap();
    buyer.last.as_mut().unwrap().bolt11 =
        Some(bolt(&hash, 42, lightning_invoice::Currency::Bitcoin, 7));
    assert!(checkout::validate_invoice(&external, &buyer, Some(1001)).is_err());
    // Authenticated metadata explicitly selects Cashu receiving; older native
    // records still require their exact installed LND payee.
    let mut cashu = external.clone();
    cashu.metadata.network = "mainnet".into();
    buyer.last.as_mut().unwrap().bolt11 =
        Some(bolt(&hash, 42, lightning_invoice::Currency::Bitcoin, 8));
    assert!(checkout::validate_invoice(&cashu, &buyer, Some(1001)).is_err());
    cashu.metadata.cashu_receive = true;
    checkout::validate_invoice(&cashu, &buyer, Some(1001)).unwrap();
    buyer.last.as_mut().unwrap().bolt11 = Some(bolt(
        &"ff".repeat(32),
        42,
        lightning_invoice::Currency::Bitcoin,
        8,
    ));
    assert!(checkout::validate_invoice(&cashu, &buyer, Some(1001)).is_err());
    buyer.last.as_mut().unwrap().bolt11 =
        Some(bolt(&hash, 43, lightning_invoice::Currency::Bitcoin, 8));
    assert!(checkout::validate_invoice(&cashu, &buyer, Some(1001)).is_err());
}

#[tokio::test]
async fn external_checkout_retains_network_and_never_dispatches_native_payment() {
    let (f, journal, _, _, _, result) = prepared().await;
    let selection = checkout::BuyerSelection {
        external: true,
        publication: serde_json::from_value(result["admission"]["publication"].clone()).unwrap(),
        metadata: checkout::Metadata {
            cashu_receive: false,
            receipt: f.receipt.clone(),
            network: "regtest".into(),
            payee: payee(),
        },
        binding: f.request.binding.clone(),
        fee_limit_sats: 0,
        payer: String::new(),
    };
    journal.retain_checkout_buyer(&selection).unwrap();
    let buyer = ln::BuyerRecord {
        binding: selection.binding.clone(),
        seller_onion: "fixture.onion".into(),
        external_exposure: false,
        native_retired: false,
        native_replacement: None,
        native_dispatched: false,
        native_result: None,
        last: None,
    };
    journal
        .prepare_buyer_rental_external_network(&buyer, &selection)
        .unwrap();
    let mut changed = selection.clone();
    changed.external = false;
    changed.payer = payee();
    assert!(journal.retain_checkout_buyer(&changed).is_err());
    drop(journal);
    let payer = Payer {
        sends: Arc::new(AtomicUsize::new(0)),
        lookups: AtomicUsize::new(0),
    };
    assert!(checkout::pay(
        f._root.path(),
        &selection.binding.id,
        Some("approval"),
        &payer,
        1001
    )
    .await
    .is_err());
    assert_eq!(payer.sends.load(Ordering::SeqCst), 0);
    assert_eq!(payer.lookups.load(Ordering::SeqCst), 0);
    let reopened = Journal::inspect(f._root.path()).await.unwrap().unwrap();
    assert!(
        reopened
            .checkout_buyer(&selection.binding.id)
            .unwrap()
            .unwrap()
            .external
    );
    assert_eq!(
        reopened.buyer_rental_currency(&selection.binding).unwrap(),
        Some(lightning_invoice::Currency::Regtest)
    );
}

fn cashu_pin(binding: &Binding) -> ln::CashuReceivePin {
    let hash = hex::encode(Sha256::digest([9; 32]));
    let metadata = hex::encode(Sha256::digest(b"rental fixture"));
    let invoice = lightning_invoice::InvoiceBuilder::new(lightning_invoice::Currency::Bitcoin)
        .description_hash(bitcoin::hashes::sha256::Hash::from_str(&metadata).unwrap())
        .payment_hash(bitcoin::hashes::sha256::Hash::from_str(&hash).unwrap())
        .payment_secret(lightning_invoice::PaymentSecret([42; 32]))
        .amount_milli_satoshis(binding.price_sats * 1000)
        .duration_since_epoch(std::time::Duration::from_secs(
            chrono::Utc::now().timestamp() as u64,
        ))
        .expiry_time(std::time::Duration::from_secs(3600))
        .min_final_cltv_expiry_delta(144)
        .build_signed(|m| {
            bitcoin::secp256k1::Secp256k1::new().sign_ecdsa_recoverable(
                m,
                &bitcoin::secp256k1::SecretKey::from_slice(&[8; 32]).unwrap(),
            )
        })
        .unwrap()
        .to_string();
    ln::CashuReceivePin::Minibits {
        address_sha256: "ab".repeat(32),
        metadata_sha256: metadata,
        description_binding: ln::CashuDescriptionBinding::MetadataHash,
        bolt11: invoice,
        verification_url: "https://minibits.cash/verify/rental-fixture".into(),
    }
}

#[tokio::test]
async fn cashu_rental_receiver_preserves_admission_hash_and_original_settlement() {
    let (f, mut journal, original, proof, service, result) = prepared_receiver(true).await;
    let binding = &f.request.binding;
    let prepared = journal.seller(binding).unwrap().unwrap();
    let pin = prepared.cashu_receive.clone().unwrap();
    assert_eq!(prepared.phase, ln::Phase::Prepared);
    assert!(prepared.bolt11.is_none());
    let wire = crate::lightning_rental_protocol::producer_response(
        &journal,
        binding,
        &binding.buyer_did,
        &binding.seller_did,
    )
    .unwrap();
    let wire = serde_json::to_value(wire).unwrap();
    assert!(wire["status"]["bolt11"].is_null());
    let paid = serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":"09".repeat(32)});
    assert!(
        journal
            .observe_cashu_receive(binding, &paid, false)
            .is_err(),
        "no grant or exposure before admission"
    );
    let provider_paid =
        serde_json::json!({"status":"OK","pr":pin.invoice(),"settled":true,"preimage":null});
    assert!(
        journal
            .observe_cashu_receive(binding, &provider_paid, false)
            .is_err(),
        "custodial attestation cannot bypass rental admission"
    );
    let prep = preparation::PublishedPreparationRequest::new(
        binding.clone(),
        "mainnet".into(),
        f.request.publication_event_id.clone(),
    )
    .unwrap();
    let path = preparation::preparation_path(binding).unwrap();
    let bytes = serde_json::to_vec(&prep).unwrap();
    let signed = crate::content_auth::sign_request(
        &f.buyer,
        &f.pin.node_did,
        &hyper::Method::POST,
        &path,
        &bytes,
        1000,
    )
    .unwrap();
    let mut headers = hyper::HeaderMap::new();
    headers.insert(crate::content_auth::REQUEST_HEADER, signed.parse().unwrap());
    let auth = preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000,
    )
    .unwrap();
    let recovered = journal
        .prepare_published_seller(&auth, &serde_json::Value::Null)
        .unwrap();
    assert_eq!(recovered.payment_hash, prepared.payment_hash);
    assert!(recovered.bolt11.is_none());
    let mut changed = serde_json::to_value(&pin).unwrap();
    changed["address_sha256"] = "cd".repeat(32).into();
    assert!(journal
        .prepare_published_seller_receiver(
            &auth,
            &serde_json::Value::Null,
            Some(serde_json::from_value(changed).unwrap())
        )
        .is_err());
    let ReservationOutcome::Fresh(live) = journal
        .reserve_published_admission(
            &original,
            &proof,
            &f.pin,
            &f.seller,
            &service.pubkey_hex(),
            1000,
        )
        .unwrap()
    else {
        panic!()
    };
    let response = fixture_signed_reply(
        &result,
        &proof.request_commitment(&f.pin, &f.seller).unwrap(),
        &service,
    );
    let evidence = response::verify_signed_response(
        &response,
        &proof,
        &f.pin,
        &f.seller,
        &service.pubkey_hex(),
        1001,
    )
    .unwrap()
    .unwrap();
    let node = InvoiceNode::new();
    let issued = journal
        .dispatch_published_invoice(&original, live, &evidence, &node, || Ok(()), 1001)
        .await
        .unwrap();
    assert_eq!(issued.payment_hash, prepared.payment_hash);
    assert_eq!(issued.bolt11.as_deref(), Some(pin.invoice()));
    assert_eq!(
        node.adds.load(Ordering::SeqCst),
        0,
        "must never create another native invoice"
    );
    let mut wrong = paid.clone();
    wrong["preimage"] = "08".repeat(32).into();
    assert!(journal
        .observe_cashu_receive(binding, &wrong, false)
        .is_err());
    journal
        .observe_cashu_receive(binding, &paid, false)
        .unwrap();
    let response = crate::lightning_rental_protocol::producer_response(
        &journal,
        binding,
        &binding.buyer_did,
        &binding.seller_did,
    )
    .unwrap();
    let response = serde_json::to_value(response).unwrap();
    assert_eq!(response["status"]["state"], "settled");
    assert!(response["capability"].is_string());
    let capability = response["capability"].clone();
    drop(journal);
    let journal = Journal::open(f._root.path()).await.unwrap();
    let repeated = crate::lightning_rental_protocol::producer_response(
        &journal,
        binding,
        &binding.buyer_did,
        &binding.seller_did,
    )
    .unwrap();
    let repeated = serde_json::to_value(repeated).unwrap();
    assert_eq!(repeated["capability"], capability);
    assert_eq!(repeated["status"]["payment_hash"], prepared.payment_hash);
    assert_eq!(node.adds.load(Ordering::SeqCst), 0);
}
