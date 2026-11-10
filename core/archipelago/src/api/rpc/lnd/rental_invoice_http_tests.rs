//! Actual provider HTTP against a synthetic TLS LND in the runner's private
//! network/tmpfs. Never writes an installed host certificate or credential.
use super::tests::certificate;
use crate::api::rpc::lnd::{
    rental_invoice::{recover_registered_original, RentalInvoiceNode},
    LND_ADMIN_MACAROON_PATH,
};
use crate::content_lightning::{self, Binding, Journal, Phase};
use base64::Engine;
use rustls_pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use sha2::Digest;
use std::{
    str::FromStr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn require_disposable_namespace() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(std::process::id(), 1, "requires isolated PID namespace");
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(
        mounts.lines().any(
            |line| line.split_whitespace().nth(4) == Some("/var/lib/archipelago")
                && line
                    .split_once(" - ")
                    .is_some_and(|(_, tail)| tail.starts_with("tmpfs "))
        ),
        "requires disposable data tmpfs"
    );
    assert!(
        !std::path::Path::new(crate::container::lnd::DEFAULT_DATA_DIR).exists(),
        "fixture must never replace existing LND data"
    );
}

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

struct State {
    hash: String,
    network: &'static str,
    issued: bool,
    settled: bool,
    canceled: bool,
    wrong_bolt: bool,
    adds: usize,
    lookups: usize,
    cancels: usize,
}
impl State {
    fn invoice(&self) -> serde_json::Value {
        let currency = if self.wrong_bolt {
            lightning_invoice::Currency::Regtest
        } else {
            lightning_invoice::Currency::Bitcoin
        };
        let key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32]).unwrap();
        let bolt = lightning_invoice::InvoiceBuilder::new(currency)
            .description("isolated fixture".into())
            .payment_hash(bitcoin::hashes::sha256::Hash::from_str(&self.hash).unwrap())
            .payment_secret(lightning_invoice::PaymentSecret([42; 32]))
            .amount_milli_satoshis(8000)
            .duration_since_epoch(Duration::from_secs(1000))
            .min_final_cltv_expiry_delta(144)
            .build_signed(|message| {
                bitcoin::secp256k1::Secp256k1::new().sign_ecdsa_recoverable(message, &key)
            })
            .unwrap()
            .to_string();
        serde_json::json!({"r_hash":base64::engine::general_purpose::STANDARD.encode(hex::decode(&self.hash).unwrap()),
            "payment_request":bolt,"value":"8", "state":if self.settled {"SETTLED"} else if self.canceled {"CANCELED"} else {"OPEN"},
            "amt_paid_sat":if self.settled {"8"} else {"0"}, "amt_paid_msat":if self.settled {"8000"} else {"0"}})
    }
}

// Callers release the journal before the production RPC opens it itself.
async fn authenticated_http_recovery(
    handler: &crate::api::handler::ApiHandler,
    binding: &Binding,
    buyer: &crate::identity::NodeIdentity,
) -> anyhow::Result<crate::lightning_rental_protocol::Response> {
    let path = crate::lightning_rental_protocol::recovery_path(binding)?;
    let bytes = serde_json::to_vec(&crate::lightning_rental_protocol::recovery_request(
        binding,
    )?)?;
    let proof = crate::content_auth::sign_request(
        buyer,
        &binding.seller_did,
        &hyper::Method::POST,
        &path,
        &bytes,
        chrono::Utc::now().timestamp(),
    )?;
    let request = hyper::Request::builder()
        .method(hyper::Method::POST)
        .uri(&path)
        .header(crate::content_auth::REQUEST_HEADER, proof)
        .body(hyper::Body::from(bytes))?;
    let response = handler.handle_request(request).await?;
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    Ok(serde_json::from_slice(
        &hyper::body::to_bytes(response.into_body()).await?,
    )?)
}

#[tokio::test]
async fn actual_handler_and_pinned_adapter_recover_original_without_replacement() {
    tokio::time::timeout(Duration::from_secs(10), async {
        require_disposable_namespace();
        let root = tempfile::tempdir().unwrap();
        let buyer = crate::identity::NodeIdentity::load_or_create(&root.path().join("buyer"))
            .await
            .unwrap();
        let seller = crate::identity::NodeIdentity::load_or_create(&root.path().join("identity"))
            .await
            .unwrap();
        let mut config = crate::config::Config::default();
        config.data_dir = root.path().to_owned();
        config.dev_mode = false;
        let handler = crate::api::handler::ApiHandler::new(
            config,
            Arc::new(crate::state::StateManager::new()),
            Arc::new(crate::monitoring::MetricsStore::new()),
            None,
            None,
        )
        .await
        .unwrap();
        let mut b = binding();
        b.buyer_did = buyer.did_key().unwrap();
        b.seller_did = seller.did_key().unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        let missing = RentalInvoiceNode::installed(&journal, &b)
            .await
            .err()
            .unwrap();
        assert_eq!(missing.to_string(), "Original seller missing");
        let unpinned = binding();
        journal.prepare_seller(unpinned.clone()).unwrap();
        let missing_pin = RentalInvoiceNode::installed(&journal, &unpinned)
            .await
            .err()
            .unwrap();
        assert_eq!(
            missing_pin.to_string(),
            "Original seller network unavailable"
        );
        assert!(!std::path::Path::new(crate::container::lnd::DEFAULT_DATA_DIR).exists());
        let info = serde_json::json!({"chains":[{"chain":"bitcoin","network":"mainnet"}]});
        let original = journal
            .prepare_seller_rental_network(&b, "mainnet", &info)
            .unwrap();
        // Prepared recovery must work before TLS material or credentials exist.
        drop(journal);
        let unsigned = hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri(crate::lightning_rental_protocol::recovery_path(&b).unwrap())
            .body(hyper::Body::from(
                serde_json::to_vec(
                    &crate::lightning_rental_protocol::recovery_request(&b).unwrap(),
                )
                .unwrap(),
            ))
            .unwrap();
        assert!(handler.handle_request(unsigned).await.is_err());
        let foreign = crate::identity::NodeIdentity::load_or_create(&root.path().join("foreign"))
            .await
            .unwrap();
        assert!(authenticated_http_recovery(&handler, &b, &foreign)
            .await
            .is_err());
        let prepared = authenticated_http_recovery(&handler, &b, &buyer)
            .await
            .unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        let prepared = serde_json::to_value(prepared).unwrap();
        let status: content_lightning::Status =
            serde_json::from_value(prepared["status"].clone()).unwrap();
        assert_eq!(status.state, Phase::Prepared);
        assert!(prepared.get("capability").is_none());
        for (buyer, seller) in [
            ("wrong", b.seller_did.as_str()),
            (b.buyer_did.as_str(), "wrong"),
        ] {
            assert!(recover_registered_original(&journal, &b, buyer, seller)
                .await
                .is_err());
        }
        assert!(!std::path::Path::new(crate::container::lnd::DEFAULT_DATA_DIR).exists());
        let cert = certificate();
        let cert_path =
            std::path::Path::new(crate::container::lnd::DEFAULT_DATA_DIR).join("tls.cert");
        std::fs::create_dir_all(cert_path.parent().unwrap()).unwrap();
        std::fs::write(cert_path, &cert.pem).unwrap();
        let macaroon_path = std::path::Path::new(LND_ADMIN_MACAROON_PATH);
        std::fs::create_dir_all(macaroon_path.parent().unwrap()).unwrap();
        std::fs::write(macaroon_path, [1, 2, 3]).unwrap(); // synthetic, namespace-only
        let certificates = CertificateDer::pem_slice_iter(&cert.pem)
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        let key = PrivateKeyDer::from_pem_slice(&cert.key).unwrap();
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let tls = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certificates, key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:18080")
            .await
            .unwrap();
        let shared = Arc::new(Mutex::new(State {
            hash: original.payment_hash.clone(),
            network: "regtest",
            issued: false,
            settled: false,
            canceled: false,
            wrong_bolt: false,
            adds: 0,
            lookups: 0,
            cancels: 0,
        }));
        let state = shared.clone();
        let server = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(socket).await.unwrap();
                let mut request = Vec::new();
                let split;
                loop {
                    let mut chunk = [0; 2048];
                    let read = stream.read(&mut chunk).await.unwrap();
                    assert!(read > 0);
                    request.extend_from_slice(&chunk[..read]);
                    assert!(request.len() <= 16384);
                    if let Some(at) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                        let header = std::str::from_utf8(&request[..at]).unwrap();
                        let length: usize = header
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                            .map(|(_, value)| value.trim().parse().unwrap())
                            .unwrap_or(0);
                        if request.len() >= at + 4 + length {
                            split = at;
                            break;
                        }
                    }
                }
                let header = std::str::from_utf8(&request[..split]).unwrap();
                assert!(header.lines().filter_map(|line| line.split_once(':')).any(
                    |(name, value)| name.eq_ignore_ascii_case("grpc-metadata-macaroon")
                        && value.trim() == "010203"
                ));
                let first = header.lines().next().unwrap();
                let reply = {
                    let mut state = state.lock().unwrap();
                    if first == "GET /v1/getinfo HTTP/1.1" {
                        serde_json::json!({"chains":[{"chain":"bitcoin","network":state.network}]})
                            .to_string()
                    } else if first == "POST /v1/invoices HTTP/1.1" {
                        let body: serde_json::Value =
                            serde_json::from_slice(&request[split + 4..]).unwrap();
                        assert_eq!(body["value"], "8");
                        let preimage = base64::engine::general_purpose::STANDARD
                            .decode(body["r_preimage"].as_str().unwrap())
                            .unwrap();
                        assert_eq!(hex::encode(sha2::Sha256::digest(preimage)), state.hash);
                        assert!(!state.issued, "duplicate AddInvoice after ambiguous reply");
                        state.issued = true;
                        state.adds += 1;
                        // Deliberately lose the entire response after creation.
                        continue;
                    } else if first == format!("GET /v1/invoice/{} HTTP/1.1", state.hash) {
                        assert!(state.issued);
                        state.lookups += 1;
                        state.invoice().to_string()
                    } else if first == "POST /v2/invoices/cancel HTTP/1.1" {
                        let body: serde_json::Value =
                            serde_json::from_slice(&request[split + 4..]).unwrap();
                        assert_eq!(
                            hex::encode(
                                base64::engine::general_purpose::STANDARD
                                    .decode(body["payment_hash"].as_str().unwrap())
                                    .unwrap()
                            ),
                            state.hash
                        );
                        state.cancels += 1;
                        state.canceled = true;
                        "{}".into()
                    } else {
                        panic!("unexpected fixture request: {first}");
                    }
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        let node = RentalInvoiceNode::installed(&journal, &b).await.unwrap();
        assert!(content_lightning::drive(&journal, &b, &node, false)
            .await
            .is_err());
        assert_eq!(journal.seller(&b).unwrap().unwrap().phase, Phase::Prepared);
        assert_eq!(shared.lock().unwrap().adds, 0);
        shared.lock().unwrap().network = "mainnet";
        let status = content_lightning::drive(&journal, &b, &node, false)
            .await
            .unwrap();
        assert_eq!(status.state, Phase::Issued);
        assert_eq!(status.payment_hash, original.payment_hash);
        assert_eq!(shared.lock().unwrap().adds, 1);
        drop(node);
        drop(journal);
        let journal = Journal::open(root.path()).await.unwrap();
        let node = RentalInvoiceNode::installed(&journal, &b).await.unwrap();
        shared.lock().unwrap().wrong_bolt = true;
        assert!(
            recover_registered_original(&journal, &b, &b.buyer_did, &b.seller_did)
                .await
                .is_err()
        );
        assert_eq!(journal.seller(&b).unwrap().unwrap().phase, Phase::Issued);
        assert!(journal.rental_authority(&b).is_err());
        {
            let mut state = shared.lock().unwrap();
            state.wrong_bolt = false;
            state.network = "regtest";
        }
        let lookups = shared.lock().unwrap().lookups;
        assert!(
            recover_registered_original(&journal, &b, &b.buyer_did, &b.seller_did)
                .await
                .is_err()
        );
        assert_eq!(shared.lock().unwrap().lookups, lookups);
        {
            let mut state = shared.lock().unwrap();
            state.network = "mainnet";
            state.settled = true;
        }
        assert_eq!(
            content_lightning::drive(&journal, &b, &node, true)
                .await
                .unwrap()
                .state,
            Phase::Settled
        );
        assert_eq!(shared.lock().unwrap().cancels, 0); // late cancel must observe settlement first
        assert_eq!(shared.lock().unwrap().adds, 1);
        let grant = crate::lightning_rental_protocol::producer_response(
            &journal,
            &b,
            &b.buyer_did,
            &b.seller_did,
        )
        .unwrap();
        let again = crate::lightning_rental_protocol::producer_response(
            &journal,
            &b,
            &b.buyer_did,
            &b.seller_did,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&grant).unwrap(),
            serde_json::to_value(&again).unwrap()
        );
        assert!(!root.path().join("content-entitlements").exists());
        let mut second = binding();
        second.buyer_did = buyer.did_key().unwrap();
        second.seller_did = seller.did_key().unwrap();
        let unpaid = journal
            .prepare_seller_rental_network(&second, "mainnet", &info)
            .unwrap();
        {
            let mut state = shared.lock().unwrap();
            state.hash = unpaid.payment_hash.clone();
            state.issued = false;
            state.settled = false;
        }
        let other_node = RentalInvoiceNode::installed(&journal, &second)
            .await
            .unwrap();
        assert_eq!(
            content_lightning::drive(&journal, &second, &other_node, false)
                .await
                .unwrap()
                .state,
            Phase::Issued
        );
        assert_eq!(
            content_lightning::drive(&journal, &second, &other_node, true)
                .await
                .unwrap()
                .state,
            Phase::CanceledUnpaid
        );
        assert_eq!(shared.lock().unwrap().adds, 2);
        assert_eq!(shared.lock().unwrap().cancels, 1);
        assert_eq!(journal.seller(&b).unwrap().unwrap().phase, Phase::Settled);
        assert!(journal.rental_authority(&second).is_err());
        let mut third = binding();
        third.buyer_did = buyer.did_key().unwrap();
        third.seller_did = seller.did_key().unwrap();
        let recovering = journal
            .prepare_seller_rental_network(&third, "mainnet", &info)
            .unwrap();
        {
            let mut state = shared.lock().unwrap();
            state.hash = recovering.payment_hash;
            state.issued = false;
            state.settled = false;
            state.canceled = false;
        }
        let third_node = RentalInvoiceNode::installed(&journal, &third)
            .await
            .unwrap();
        content_lightning::drive(&journal, &third, &third_node, false)
            .await
            .unwrap();
        shared.lock().unwrap().settled = true;
        drop(journal);
        let recovered = authenticated_http_recovery(&handler, &third, &buyer)
            .await
            .unwrap();
        let journal = Journal::open(root.path()).await.unwrap();
        assert!(serde_json::to_value(recovered).unwrap()["capability"].is_string());
        assert_eq!(
            journal.seller(&third).unwrap().unwrap().phase,
            Phase::Settled
        );
        assert_eq!(shared.lock().unwrap().adds, 3);
        assert_eq!(shared.lock().unwrap().cancels, 1);
        // Terminal paid/canceled recovery needs no installed wallet certificate.
        std::fs::remove_file(
            std::path::Path::new(crate::container::lnd::DEFAULT_DATA_DIR).join("tls.cert"),
        )
        .unwrap();
        drop(journal);
        let recovered = authenticated_http_recovery(&handler, &b, &buyer)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(recovered).unwrap(),
            serde_json::to_value(again).unwrap()
        );
        let canceled = authenticated_http_recovery(&handler, &second, &buyer)
            .await
            .unwrap();
        let status: content_lightning::Status =
            serde_json::from_value(serde_json::to_value(canceled).unwrap()["status"].clone())
                .unwrap();
        assert_eq!(status.state, Phase::CanceledUnpaid);
        assert!(!root.path().join("content-entitlements").exists());
        server.abort();
        let _ = server.await;
    })
    .await
    .expect("bounded actual rental adapter HTTP fixture");
}
