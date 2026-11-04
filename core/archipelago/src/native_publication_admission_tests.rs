use super::*;

#[path = "native_rental_checkout_driver_tests.rs"]
mod checkout_driver_tests;
#[path = "native_publication_preparation_storage_tests.rs"]
mod preparation_storage_tests;

struct Fixture {
    _root: tempfile::TempDir,
    seller: NodeIdentity,
    buyer: NodeIdentity,
    pin: InstallationPin,
    receipt: Receipt,
    request: PublishedCreationRequest,
}
impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let seller = NodeIdentity::load_or_create(&root.path().join("seller"))
            .await
            .unwrap();
        let buyer = NodeIdentity::load_or_create(&root.path().join("buyer"))
            .await
            .unwrap();
        let pin = InstallationPin {
            node_did: seller.did_key().unwrap(),
            app_audience: "fixture-indeehub".into(),
        };
        let request_id = "11111111-1111-4111-8111-111111111111".to_string();
        let mut receipt = Receipt {
            version: 1,
            content_id: format!("registered_{request_id}"),
            request_id,
            nonce: "a".repeat(64),
            app_audience: pin.app_audience.clone(),
            node_did: pin.node_did.clone(),
            producer: "b".repeat(64),
            project_id: "fixture-film".into(),
            price_sats: 42,
            viewing_seconds: 60,
            expires_at: 1000,
            sha256: "c".repeat(64),
            size_bytes: "123".into(),
            payment_methods: vec!["lightning".into()],
            issued_at: 900,
            signature: String::new(),
        };
        receipt.signature = seller.sign(&receipt.preimage().unwrap());
        let binding = Binding {
            id: "22222222-2222-4222-8222-222222222222".into(),
            buyer_did: buyer.did_key().unwrap(),
            seller_did: seller.did_key().unwrap(),
            content_id: receipt.content_id.clone(),
            price_sats: 42,
            rental: Some(crate::registered_rental_terms::RegisteredRentalTerms {
                version: 1,
                content_sha256: receipt.sha256.clone(),
                content_size: 123,
                terms_sha256: crate::registered_media::terms(&receipt).unwrap(),
                viewing_seconds: 60,
            }),
        };
        let request = PublishedCreationRequest::new(
            binding,
            crate::content_lightning::rental_network_name(&lightning_invoice::Currency::Regtest)
                .into(),
            "d".repeat(64),
            "e".repeat(64),
        )
        .unwrap();
        Self {
            _root: root,
            seller,
            buyer,
            pin,
            receipt,
            request,
        }
    }
    fn signed(&self, bytes: &[u8]) -> (hyper::HeaderMap, String) {
        let path = crate::lightning_rental_protocol::creation_path(&self.request.binding).unwrap();
        let proof = crate::content_auth::sign_request(
            &self.buyer,
            &self.pin.node_did,
            &hyper::Method::POST,
            &path,
            bytes,
            1000,
        )
        .unwrap();
        let mut headers = hyper::HeaderMap::new();
        headers.insert(crate::content_auth::REQUEST_HEADER, proof.parse().unwrap());
        (headers, path)
    }
    fn authenticated(&self) -> AuthenticatedCreation {
        let bytes = serde_json::to_vec(&self.request).unwrap();
        let (headers, path) = self.signed(&bytes);
        authenticate_creation(
            &headers,
            &hyper::Method::POST,
            &path,
            &bytes,
            &self.pin.node_did,
            1000,
        )
        .unwrap()
    }
    fn intent(&self) -> AdmissionIntent {
        AdmissionIntent::from_authenticated(
            &self.authenticated(),
            self.receipt.clone(),
            &self.pin,
            &self.seller,
        )
        .unwrap()
    }
}

#[tokio::test]
async fn selected_publication_is_inside_the_buyers_authenticated_envelope() {
    let f = Fixture::new().await;
    let bytes = serde_json::to_vec(&f.request).unwrap();
    let (headers, path) = f.signed(&bytes);
    assert!(authenticate_creation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000
    )
    .is_ok());
    let mut changed = f.request.clone();
    changed.publication_event_id = "f".repeat(64);
    assert!(authenticate_creation(
        &headers,
        &hyper::Method::POST,
        &path,
        &serde_json::to_vec(&changed).unwrap(),
        &f.pin.node_did,
        1000
    )
    .is_err());
    assert!(authenticate_creation(
        &hyper::HeaderMap::new(),
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000
    )
    .is_err());
}

#[tokio::test]
async fn commitment_covers_network_hash_publication_and_complete_financial_binding() {
    let f = Fixture::new().await;
    let original = f.request.commitment().unwrap();
    let mut changes = Vec::new();
    let mut r = f.request.clone();
    r.network =
        crate::content_lightning::rental_network_name(&lightning_invoice::Currency::Bitcoin).into();
    changes.push(r);
    let mut r = f.request.clone();
    r.prepared_payment_hash = "f".repeat(64);
    changes.push(r);
    let mut r = f.request.clone();
    r.publication_event_id = "f".repeat(64);
    changes.push(r);
    let mut r = f.request.clone();
    r.binding.id = "33333333-3333-4333-8333-333333333333".into();
    changes.push(r);
    let mut r = f.request.clone();
    r.binding.price_sats += 1;
    changes.push(r);
    let mut r = f.request.clone();
    r.binding.rental.as_mut().unwrap().viewing_seconds += 1;
    changes.push(r);
    let mut r = f.request.clone();
    r.binding.rental.as_mut().unwrap().content_size += 1;
    changes.push(r);
    let mut r = f.request.clone();
    r.binding.rental.as_mut().unwrap().terms_sha256 = "f".repeat(64);
    changes.push(r);
    for changed in changes {
        assert_ne!(changed.commitment().unwrap(), original);
    }
}

#[tokio::test]
async fn legacy_or_extended_envelopes_are_not_silently_upgraded() {
    let f = Fixture::new().await;
    let mut value = serde_json::to_value(&f.request).unwrap();
    value["version"] = serde_json::json!(1);
    let bytes = serde_json::to_vec(&value).unwrap();
    let (headers, path) = f.signed(&bytes);
    assert!(authenticate_creation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000
    )
    .is_err());
    value["version"] = serde_json::json!(2);
    value["external_exposure"] = serde_json::json!(true);
    assert!(serde_json::from_value::<PublishedCreationRequest>(value).is_err());
    let mut changed = f.request.clone();
    changed.binding.id = "22222222-2222-1222-8222-222222222222".into();
    assert!(changed.validate().is_err());
}

#[tokio::test]
async fn proof_matches_ordered_app_wire_and_domain_action_are_bound() {
    let f = Fixture::new().await;
    let intent = f.intent();
    let proof = intent
        .sign(Action::Admit, 1200, [7; 32], &f.pin, &f.seller)
        .unwrap();
    let value = serde_json::to_value(&proof).unwrap();
    assert_eq!(value["action"], "admit");
    assert_eq!(value["intent"]["operationId"], f.request.binding.id);
    assert_eq!(
        value["intent"]["bindingSha256"],
        f.request.commitment().unwrap()
    );
    let canonical = intent.canonical(&f.pin, &f.seller).unwrap();
    let preimage = serde_json::to_vec(&serde_json::json!([
        "archipelago.indeehub.native-lightning-admission.request.v1",
        "admit",
        1200,
        hex::encode([7u8; 32]),
        canonical
    ]))
    .unwrap();
    assert!(NodeIdentity::verify(&f.seller.pubkey_hex(), &preimage, &proof.signature).unwrap());
    let mut changed: serde_json::Value = serde_json::from_slice(&preimage).unwrap();
    changed[1] = serde_json::json!("lookup");
    assert!(!NodeIdentity::verify(
        &f.seller.pubkey_hex(),
        &serde_json::to_vec(&changed).unwrap(),
        &proof.signature
    )
    .unwrap());
    assert_ne!(Action::Admit.path(), Action::Lookup.path());
}

#[tokio::test]
async fn authenticated_buyer_cannot_change_original_receipt_terms_or_installation() {
    let f = Fixture::new().await;
    let authenticated = f.authenticated();
    let mut receipt = f.receipt.clone();
    receipt.price_sats += 1;
    receipt.signature = f.seller.sign(&receipt.preimage().unwrap());
    assert!(
        AdmissionIntent::from_authenticated(&authenticated, receipt, &f.pin, &f.seller).is_err()
    );
    let pin = InstallationPin {
        app_audience: "other-installation".into(),
        node_did: f.pin.node_did.clone(),
    };
    assert!(AdmissionIntent::from_authenticated(
        &authenticated,
        f.receipt.clone(),
        &pin,
        &f.seller
    )
    .is_err());
    let mut receipt = f.receipt.clone();
    receipt.signature = "0".repeat(128);
    assert!(
        AdmissionIntent::from_authenticated(&authenticated, receipt, &f.pin, &f.seller).is_err()
    );
}

#[tokio::test]
async fn fresh_lookup_proof_preserves_original_intent_without_extending_receipt() {
    let f = Fixture::new().await;
    let intent = f.intent();
    let first = intent
        .sign(Action::Lookup, 1200, [1; 32], &f.pin, &f.seller)
        .unwrap();
    let later = intent
        .sign(Action::Lookup, 1300, [2; 32], &f.pin, &f.seller)
        .unwrap();
    assert_eq!(
        serde_json::to_value(&first.intent).unwrap(),
        serde_json::to_value(&later.intent).unwrap()
    );
    assert_eq!(later.intent.receipt.expires_at, 1000);
    assert_ne!(first.signature, later.signature);
}

async fn golden_fixture() -> (Fixture, serde_json::Value) {
    let vector: serde_json::Value = serde_json::from_str(include_str!(
        "native_publication_admission/fixtures/v2.json"
    ))
    .unwrap();
    let mut f = Fixture::new().await;
    for (directory, field) in [("seller", "testSeedHex"), ("buyer", "buyerTestSeedHex")] {
        // Deliberately public synthetic seeds, never installation/user keys.
        std::fs::write(
            f._root.path().join(directory).join("node_key"),
            hex::decode(vector[field].as_str().unwrap()).unwrap(),
        )
        .unwrap();
    }
    f.seller = NodeIdentity::load_existing(&f._root.path().join("seller"))
        .await
        .unwrap();
    f.buyer = NodeIdentity::load_existing(&f._root.path().join("buyer"))
        .await
        .unwrap();
    f.pin = InstallationPin {
        node_did: vector["pin"]["nodeDid"].as_str().unwrap().into(),
        app_audience: vector["pin"]["appAudience"].as_str().unwrap().into(),
    };
    f.receipt = serde_json::from_value(vector["proof"]["intent"]["receipt"].clone()).unwrap();
    f.request = serde_json::from_value(vector["creation"].clone()).unwrap();
    (f, vector)
}

#[tokio::test]
async fn independent_nodejs_v2_commitment_and_app_proof_match_exactly() {
    let (f, vector) = golden_fixture().await;
    assert_eq!(
        serde_json::to_string(&(CREATION_DOMAIN, &f.request)).unwrap(),
        vector["creationPreimageUtf8"].as_str().unwrap()
    );
    let intent = f.intent();
    assert_eq!(
        canonical_receipt(&f.receipt, &f.pin, &f.seller).unwrap(),
        vector["receiptCanonical"].as_str().unwrap()
    );
    assert_eq!(
        intent.canonical(&f.pin, &f.seller).unwrap(),
        vector["canonicalIntent"].as_str().unwrap()
    );
    let proof = intent
        .sign(Action::Admit, 1200, [0xde; 32], &f.pin, &f.seller)
        .unwrap();
    assert_eq!(
        proof.request_commitment(&f.pin, &f.seller).unwrap(),
        vector["requestSha256"].as_str().unwrap()
    );
    assert_eq!(serde_json::to_value(proof).unwrap(), vector["proof"]);
    let lookup = intent
        .sign(Action::Lookup, 1300, [0xdf; 32], &f.pin, &f.seller)
        .unwrap();
    assert_eq!(
        serde_json::to_value(&lookup).unwrap(),
        vector["lookupProof"]
    );
    assert_eq!(
        lookup.request_commitment(&f.pin, &f.seller).unwrap(),
        vector["lookupRequestSha256"].as_str().unwrap()
    );
    assert!(response::verify_signed_response(
        &serde_json::to_vec(&vector["response"]).unwrap(),
        &lookup,
        &f.pin,
        &f.seller,
        vector["appResponsePublicKey"].as_str().unwrap(),
        1301
    )
    .unwrap()
    .is_none());
}

#[tokio::test]
async fn signed_reply_cannot_cross_request_action_nonce_key_or_freshness() {
    let (f, vector) = golden_fixture().await;
    let intent = f.intent();
    let lookup = intent
        .sign(Action::Lookup, 1300, [0xdf; 32], &f.pin, &f.seller)
        .unwrap();
    let bytes = serde_json::to_vec(&vector["response"]).unwrap();
    let app_key = vector["appResponsePublicKey"].as_str().unwrap();
    for now in [1270, 1362] {
        assert!(
            response::verify_signed_response(&bytes, &lookup, &f.pin, &f.seller, app_key, now)
                .is_err()
        );
    }
    for other in [
        intent
            .sign(Action::Admit, 1300, [0xdf; 32], &f.pin, &f.seller)
            .unwrap(),
        intent
            .sign(Action::Lookup, 1300, [0xdc; 32], &f.pin, &f.seller)
            .unwrap(),
    ] {
        assert!(
            response::verify_signed_response(&bytes, &other, &f.pin, &f.seller, app_key, 1301)
                .is_err()
        );
    }
    let wrong = NodeIdentity::load_or_create(&f._root.path().join("wrong-service"))
        .await
        .unwrap();
    for key in [
        wrong.pubkey_hex(),
        f.seller.pubkey_hex(),
        f.buyer.pubkey_hex(),
    ] {
        assert!(
            response::verify_signed_response(&bytes, &lookup, &f.pin, &f.seller, &key, 1301)
                .is_err()
        );
    }
    for (field, value) in [
        ("signature", serde_json::json!("0".repeat(128))),
        ("requestSha256", serde_json::json!("0".repeat(64))),
        ("issuedAt", serde_json::json!(1302)),
        ("version", serde_json::json!(2)),
        ("publicKey", serde_json::json!(app_key)),
        (
            "result",
            serde_json::json!({"state":"absent", "create":true}),
        ),
    ] {
        let mut altered = vector["response"].clone();
        altered[field] = value;
        assert!(response::verify_signed_response(
            &serde_json::to_vec(&altered).unwrap(),
            &lookup,
            &f.pin,
            &f.seller,
            app_key,
            1301
        )
        .is_err());
    }
    assert!(response::verify_signed_response(
        br#"{"state":"absent"}"#,
        &lookup,
        &f.pin,
        &f.seller,
        app_key,
        1301
    )
    .is_err());
}

async fn published_response(
    price: u64,
    extras: Vec<nostr_sdk::Tag>,
) -> (Fixture, AdmissionIntent, Vec<u8>) {
    use nostr_sdk::{EventBuilder, Keys, Kind, Tag, Timestamp};
    let mut f = Fixture::new().await;
    let keys = Keys::generate();
    f.receipt.producer = keys.public_key().to_hex();
    f.receipt.signature = f.seller.sign(&f.receipt.preimage().unwrap());
    f.request.binding.rental.as_mut().unwrap().terms_sha256 =
        crate::registered_media::terms(&f.receipt).unwrap();
    let terms = serde_json::json!({"nodeDid":f.receipt.node_did,"contentId":f.receipt.content_id,
        "sha256":f.receipt.sha256,"priceSats":price,"viewingSeconds":f.receipt.viewing_seconds,
        "paymentMethods":f.receipt.payment_methods});
    let tag = |name: &str, value: String| Tag::parse(vec![name.to_string(), value]).unwrap();
    let mut tags = vec![
        tag("d", f.receipt.project_id.clone()),
        tag("title", "Fixture".into()),
        tag("protocol", "archipelago-rental-v1".into()),
        tag("t", "archipelago-rental-v1".into()),
        tag("rental", terms.to_string()),
    ];
    tags.extend(extras);
    let event = EventBuilder::new(Kind::Custom(34235), "fixture")
        .tags(tags)
        .custom_created_at(Timestamp::from(1000u64))
        .sign_with_keys(&keys)
        .unwrap();
    f.request.publication_event_id = event.id.to_string();
    let intent = f.intent();
    let bytes = serde_json::to_vec(&serde_json::json!({"state":"admitted", "admission": {
        "version":1,"nodeDid":f.pin.node_did,"appAudience":f.pin.app_audience,
        "operationId":f.request.binding.id,"buyerDid":f.request.binding.buyer_did,
        "bindingSha256":intent.binding_sha256,"publication":event,"admittedAt":1000
    }}))
    .unwrap();
    (f, intent, bytes)
}

fn fixture_signed_reply(
    result: &serde_json::Value,
    request_sha: &str,
    app: &NodeIdentity,
) -> Vec<u8> {
    let canonical = if result["state"] == "absent" {
        serde_json::json!(["absent"])
    } else {
        let a = &result["admission"];
        let e = &a["publication"];
        serde_json::json!([
            "admitted",
            a["version"],
            a["nodeDid"],
            a["appAudience"],
            a["operationId"],
            a["buyerDid"],
            a["bindingSha256"],
            [
                e["id"],
                e["pubkey"],
                e["created_at"],
                e["kind"],
                e["tags"],
                e["content"],
                e["sig"]
            ],
            a["admittedAt"]
        ])
    };
    let preimage = serde_json::to_vec(&serde_json::json!([
        "archipelago.indeehub.native-lightning-admission.response.v1",
        1001,
        request_sha,
        canonical.to_string()
    ]))
    .unwrap();
    serde_json::to_vec(
        &serde_json::json!({"version":1,"issuedAt":1001,"requestSha256":request_sha,
        "result":result,"signature":app.sign(&preimage)}),
    )
    .unwrap()
}

#[tokio::test]
async fn signed_admitted_reply_still_requires_original_binding_and_producer_signature() {
    let (f, intent, bytes) = published_response(42, vec![]).await;
    let app = NodeIdentity::load_or_create(&f._root.path().join("service"))
        .await
        .unwrap();
    let request = intent
        .sign(Action::Admit, 1000, [7; 32], &f.pin, &f.seller)
        .unwrap();
    let request_sha = request.request_commitment(&f.pin, &f.seller).unwrap();
    let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let signed = fixture_signed_reply(&result, &request_sha, &app);
    let admitted = response::verify_signed_response(
        &signed,
        &request,
        &f.pin,
        &f.seller,
        &app.pubkey_hex(),
        1001,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&admitted.admission_bytes().unwrap()).unwrap(),
        result["admission"]
    );
    assert_eq!(admitted.signed_reply_bytes(), signed.as_slice());
    let service_key = app.pubkey_hex();
    admitted
        .check_retention_binding(&intent.binding_sha256, &request_sha, &service_key)
        .unwrap();
    let other = "0".repeat(64);
    for (creation, request, key) in [
        (other.as_str(), request_sha.as_str(), service_key.as_str()),
        (
            intent.binding_sha256.as_str(),
            other.as_str(),
            service_key.as_str(),
        ),
        (
            intent.binding_sha256.as_str(),
            request_sha.as_str(),
            other.as_str(),
        ),
    ] {
        assert!(admitted
            .check_retention_binding(creation, request, key)
            .is_err());
    }
    let mut wrong_binding = result.clone();
    wrong_binding["admission"]["bindingSha256"] = serde_json::json!("0".repeat(64));
    let mut bad_publication = result.clone();
    bad_publication["admission"]["publication"]["sig"] = serde_json::json!("0".repeat(128));
    let mut future_admission = result.clone();
    future_admission["admission"]["admittedAt"] = serde_json::json!(1002);
    for altered in [
        wrong_binding,
        bad_publication,
        future_admission,
        serde_json::json!({"state":"absent"}),
    ] {
        // Even a correctly signed service response is not arbitrary authority.
        let signed = fixture_signed_reply(&altered, &request_sha, &app);
        assert!(response::verify_signed_response(
            &signed,
            &request,
            &f.pin,
            &f.seller,
            &app.pubkey_hex(),
            1001
        )
        .is_err());
    }
}

#[tokio::test]
async fn response_requires_exact_original_and_valid_signed_publication() {
    let (_f, intent, bytes) = published_response(42, vec![]).await;
    let parsed = response::parse_bound_response(&bytes, Action::Admit, &intent)
        .unwrap()
        .unwrap();
    let retained: serde_json::Value =
        serde_json::from_slice(&parsed.retained_bytes().unwrap()).unwrap();
    assert_eq!(retained["admittedAt"], 1000);
    assert!(
        response::parse_bound_response(&bytes, Action::Lookup, &intent)
            .unwrap()
            .is_some()
    );
    for (field, value) in [
        ("version", serde_json::json!(2)),
        ("operationId", serde_json::json!("changed")),
        ("appAudience", serde_json::json!("other-app")),
        ("nodeDid", serde_json::json!("changed")),
        ("buyerDid", serde_json::json!("changed")),
        ("bindingSha256", serde_json::json!("f".repeat(64))),
        ("admittedAt", serde_json::json!(MAX_SAFE_INTEGER + 1)),
    ] {
        let mut changed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        changed["admission"][field] = value;
        assert!(response::parse_bound_response(
            &serde_json::to_vec(&changed).unwrap(),
            Action::Lookup,
            &intent
        )
        .is_err());
    }
    let mut changed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    changed["admission"]["publication"]["sig"] = serde_json::json!("0".repeat(128));
    assert!(response::parse_bound_response(
        &serde_json::to_vec(&changed).unwrap(),
        Action::Admit,
        &intent
    )
    .is_err());
}

#[tokio::test]
async fn lookup_absence_never_becomes_admission_and_extra_fields_are_refused() {
    let f = Fixture::new().await;
    let intent = f.intent();
    assert!(
        response::parse_bound_response(br#"{"state":"absent"}"#, Action::Lookup, &intent)
            .unwrap()
            .is_none()
    );
    assert!(
        response::parse_bound_response(br#"{"state":"absent"}"#, Action::Admit, &intent).is_err()
    );
    assert!(response::parse_bound_response(
        br#"{"state":"absent","create":true}"#,
        Action::Lookup,
        &intent
    )
    .is_err());
    assert!(response::parse_bound_response(&vec![b' '; 65_537], Action::Lookup, &intent).is_err());
}

#[tokio::test]
async fn correctly_signed_but_changed_terms_or_ambiguous_tags_are_refused() {
    let (_f, intent, bytes) = published_response(43, vec![]).await;
    assert!(response::parse_bound_response(&bytes, Action::Admit, &intent).is_err());
    for extra in [
        vec!["protocol", "archipelago-rental-v1"],
        vec![
            "legacy-discussion",
            "https://fixture:fixture@invalid.test/content/film",
        ],
    ] {
        let tag = nostr_sdk::Tag::parse(extra).unwrap();
        let (_f, intent, bytes) = published_response(42, vec![tag]).await;
        assert!(response::parse_bound_response(&bytes, Action::Admit, &intent).is_err());
    }
}

struct RetentionFixture {
    owner: Fixture,
    intent: AdmissionIntent,
    request_sha256: String,
    service_key: String,
    signed: Vec<u8>,
    evidence: response::VerifiedAdmissionEvidence,
}
async fn retention_fixture(padded: bool) -> RetentionFixture {
    let (owner, intent, bytes) = published_response(42, vec![]).await;
    let app = NodeIdentity::load_or_create(&owner._root.path().join("retained-service"))
        .await
        .unwrap();
    let request = intent
        .sign(Action::Admit, 1000, [8; 32], &owner.pin, &owner.seller)
        .unwrap();
    let request_sha256 = request
        .request_commitment(&owner.pin, &owner.seller)
        .unwrap();
    let result = serde_json::from_slice(&bytes).unwrap();
    let mut signed = fixture_signed_reply(&result, &request_sha256, &app);
    if padded {
        signed.resize(64 * 1024, b' ');
    }
    let service_key = app.pubkey_hex();
    let evidence = response::verify_signed_response(
        &signed,
        &request,
        &owner.pin,
        &owner.seller,
        &service_key,
        1001,
    )
    .unwrap()
    .unwrap();
    RetentionFixture {
        owner,
        intent,
        request_sha256,
        service_key,
        signed,
        evidence,
    }
}

#[tokio::test]
async fn signed_evidence_survives_reopen_without_becoming_a_dispatch_capability() {
    use crate::content_lightning::{published_evidence::RetainedAdmissionReference, Journal};
    let f = retention_fixture(true).await;
    let root = f.owner._root.path().join("evidence-journal");
    let journal = Journal::open(&root).await.unwrap();
    assert!(
        serde_json::to_vec(&String::from_utf8(f.signed.clone()).unwrap())
            .unwrap()
            .len()
            > 65536
    );
    let reference = journal
        .retain_admission_evidence(
            &f.evidence,
            &f.intent.binding_sha256,
            &f.request_sha256,
            &f.service_key,
        )
        .unwrap();
    let same = journal
        .retain_admission_evidence(
            &f.evidence,
            &f.intent.binding_sha256,
            &f.request_sha256,
            &f.service_key,
        )
        .unwrap();
    let serialized = serde_json::to_vec(&reference).unwrap();
    assert_eq!(serialized, serde_json::to_vec(&same).unwrap());
    let mut forged = serde_json::to_value(&reference).unwrap();
    forged["dispatch"] = serde_json::json!(true);
    assert!(serde_json::from_value::<RetainedAdmissionReference>(forged).is_err());
    drop(journal);
    let journal = Journal::open(&root).await.unwrap();
    let recovered: RetainedAdmissionReference = serde_json::from_slice(&serialized).unwrap();
    // The API yields only raw bytes, not VerifiedAdmissionEvidence or a token.
    assert_eq!(
        journal
            .read_retained_admission_bytes(
                &recovered,
                &f.intent.binding_sha256,
                &f.request_sha256,
                &f.service_key
            )
            .unwrap(),
        f.signed
    );
}

#[tokio::test]
async fn retained_evidence_refuses_wrong_associations_before_writing() {
    use crate::content_lightning::{published_evidence::RetainedAdmissionReference, Journal};
    let f = retention_fixture(false).await;
    let root = f.owner._root.path().join("evidence-journal");
    let journal = Journal::open(&root).await.unwrap();
    let wrong = "0".repeat(64);
    for (creation, request, key) in [
        (
            wrong.as_str(),
            f.request_sha256.as_str(),
            f.service_key.as_str(),
        ),
        (
            f.intent.binding_sha256.as_str(),
            wrong.as_str(),
            f.service_key.as_str(),
        ),
        (
            f.intent.binding_sha256.as_str(),
            f.request_sha256.as_str(),
            wrong.as_str(),
        ),
    ] {
        assert!(journal
            .retain_admission_evidence(&f.evidence, creation, request, key)
            .is_err());
    }
    assert_eq!(
        std::fs::read_dir(root.join("content-lightning"))
            .unwrap()
            .count(),
        1
    );
    let reference = journal
        .retain_admission_evidence(
            &f.evidence,
            &f.intent.binding_sha256,
            &f.request_sha256,
            &f.service_key,
        )
        .unwrap();
    for (field, value) in [
        ("version", serde_json::json!(2)),
        ("creation_sha256", serde_json::json!(wrong)),
        ("request_sha256", serde_json::json!(wrong)),
        ("service_public_key", serde_json::json!(wrong)),
        ("reply_sha256", serde_json::json!("../foreign")),
    ] {
        let mut altered = serde_json::to_value(&reference).unwrap();
        altered[field] = value;
        let altered: RetainedAdmissionReference = serde_json::from_value(altered).unwrap();
        assert!(journal
            .read_retained_admission_bytes(
                &altered,
                &f.intent.binding_sha256,
                &f.request_sha256,
                &f.service_key
            )
            .is_err());
    }
}

#[tokio::test]
async fn retained_evidence_never_follows_symlinks_or_repairs_damaged_blobs() {
    use crate::content_lightning::Journal;
    use std::os::unix::fs::{symlink, PermissionsExt};
    let f = retention_fixture(false).await;
    let root = f.owner._root.path().join("evidence-journal");
    let journal = Journal::open(&root).await.unwrap();
    let reference = journal
        .retain_admission_evidence(
            &f.evidence,
            &f.intent.binding_sha256,
            &f.request_sha256,
            &f.service_key,
        )
        .unwrap();
    let digest = hex::encode(Sha256::digest(&f.signed));
    let blob = root
        .join("content-lightning")
        .join(format!("publication-evidence-{digest}.json"));
    let foreign = f.owner._root.path().join("foreign-sentinel");
    std::fs::write(&foreign, b"do not modify").unwrap();
    std::fs::remove_file(&blob).unwrap();
    symlink(&foreign, &blob).unwrap();
    assert!(journal
        .read_retained_admission_bytes(
            &reference,
            &f.intent.binding_sha256,
            &f.request_sha256,
            &f.service_key
        )
        .is_err());
    assert!(journal
        .retain_admission_evidence(
            &f.evidence,
            &f.intent.binding_sha256,
            &f.request_sha256,
            &f.service_key
        )
        .is_err());
    assert_eq!(std::fs::read(&foreign).unwrap(), b"do not modify");
    std::fs::remove_file(&blob).unwrap();
    for damaged in [b"partial".to_vec(), vec![b'x'; 65537]] {
        std::fs::write(&blob, &damaged).unwrap();
        std::fs::set_permissions(&blob, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(journal
            .read_retained_admission_bytes(
                &reference,
                &f.intent.binding_sha256,
                &f.request_sha256,
                &f.service_key
            )
            .is_err());
        assert!(journal
            .retain_admission_evidence(
                &f.evidence,
                &f.intent.binding_sha256,
                &f.request_sha256,
                &f.service_key
            )
            .is_err());
        assert_eq!(std::fs::read(&blob).unwrap(), damaged);
    }
    std::fs::write(&blob, &f.signed).unwrap();
    std::fs::set_permissions(&blob, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(journal
        .read_retained_admission_bytes(
            &reference,
            &f.intent.binding_sha256,
            &f.request_sha256,
            &f.service_key
        )
        .is_err());
}

fn preparation_headers(
    f: &Fixture,
    signer: &NodeIdentity,
    bytes: &[u8],
    path: &str,
) -> hyper::HeaderMap {
    let proof = crate::content_auth::sign_request(
        signer,
        &f.pin.node_did,
        &hyper::Method::POST,
        path,
        bytes,
        1000,
    )
    .unwrap();
    let mut headers = hyper::HeaderMap::new();
    headers.insert(crate::content_auth::REQUEST_HEADER, proof.parse().unwrap());
    headers
}
fn preparation_request(f: &Fixture) -> preparation::PublishedPreparationRequest {
    preparation::PublishedPreparationRequest::new(
        f.request.binding.clone(),
        f.request.network.clone(),
        f.request.publication_event_id.clone(),
    )
    .unwrap()
}

#[tokio::test]
async fn preparation_authenticates_selected_publication_without_creation_authority() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let path = preparation::preparation_path(request.binding()).unwrap();
    let bytes = serde_json::to_vec(&request).unwrap();
    let headers = preparation_headers(&f, &f.buyer, &bytes, &path);
    let accepted = preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000,
    )
    .unwrap();
    assert_eq!(
        accepted.request().commitment().unwrap(),
        request.commitment().unwrap()
    );
    assert_eq!(accepted.request().network(), f.request.network);
    assert_eq!(
        accepted.request().publication_event_id(),
        f.request.publication_event_id
    );
    assert_ne!(
        request.commitment().unwrap(),
        f.request.commitment().unwrap()
    );
    let mut changed = serde_json::to_value(&request).unwrap();
    changed["publication_event_id"] = serde_json::json!("e".repeat(64));
    assert!(preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &path,
        &serde_json::to_vec(&changed).unwrap(),
        &f.pin.node_did,
        1000
    )
    .is_err());
    assert!(authenticate_creation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000
    )
    .is_err());
    // Even a structurally valid final creation body cannot borrow preparation's
    // buyer proof after the producer appends its prepared hash or changes path.
    assert!(authenticate_creation(
        &headers,
        &hyper::Method::POST,
        &crate::lightning_rental_protocol::creation_path(&f.request.binding).unwrap(),
        &serde_json::to_vec(&f.request).unwrap(),
        &f.pin.node_did,
        1000
    )
    .is_err());
}

#[tokio::test]
async fn preparation_refuses_legacy_extra_fields_wrong_signer_path_and_stale_proofs() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let path = preparation::preparation_path(request.binding()).unwrap();
    let bytes = serde_json::to_vec(&request).unwrap();
    let headers = preparation_headers(&f, &f.buyer, &bytes, &path);
    for (field, value) in [
        ("version", serde_json::json!(1)),
        ("dispatch", serde_json::json!(true)),
        ("prepared_payment_hash", serde_json::json!("0".repeat(64))),
    ] {
        let mut changed = serde_json::to_value(&request).unwrap();
        changed[field] = value;
        let bytes = serde_json::to_vec(&changed).unwrap();
        let signed = preparation_headers(&f, &f.buyer, &bytes, &path);
        assert!(preparation::authenticate_preparation(
            &signed,
            &hyper::Method::POST,
            &path,
            &bytes,
            &f.pin.node_did,
            1000
        )
        .is_err());
    }
    let wrong_signer = preparation_headers(&f, &f.seller, &bytes, &path);
    assert!(preparation::authenticate_preparation(
        &wrong_signer,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        1000
    )
    .is_err());
    assert!(preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &path,
        &bytes,
        &f.pin.node_did,
        10000
    )
    .is_err());
    assert!(preparation::authenticate_preparation(
        &headers,
        &hyper::Method::GET,
        &path,
        &bytes,
        &f.pin.node_did,
        1000
    )
    .is_err());
    assert!(preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &crate::lightning_rental_protocol::creation_path(request.binding()).unwrap(),
        &bytes,
        &f.pin.node_did,
        1000
    )
    .is_err());
    assert!(preparation::authenticate_preparation(
        &headers,
        &hyper::Method::POST,
        &path,
        &vec![b' '; 16385],
        &f.pin.node_did,
        1000
    )
    .is_err());
}

#[tokio::test]
async fn preparation_commitment_covers_financial_binding_network_and_publication() {
    let f = Fixture::new().await;
    let request = preparation_request(&f);
    let commitment = request.commitment().unwrap();
    let mut binding = request.binding().clone();
    binding.price_sats += 1;
    let changed = preparation::PublishedPreparationRequest::new(
        binding,
        request.network().into(),
        request.publication_event_id().into(),
    )
    .unwrap();
    assert_ne!(commitment, changed.commitment().unwrap());
    let changed = preparation::PublishedPreparationRequest::new(
        request.binding().clone(),
        crate::content_lightning::rental_network_name(&lightning_invoice::Currency::Bitcoin).into(),
        request.publication_event_id().into(),
    )
    .unwrap();
    assert_ne!(commitment, changed.commitment().unwrap());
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
    assert_ne!(commitment, changed.commitment().unwrap());
}
