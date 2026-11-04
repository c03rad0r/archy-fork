//! Source-only tests; native execution requires separate admission.
use super::*;
fn payload() -> RequestPayload {
    RequestPayload {
        from_did: "did:key:fixture".into(),
        version: "fixture".into(),
        name: None,
        message: None,
    }
}
fn request(a: &Keys, b: &Keys) -> Event {
    prepare_with_keys(
        a,
        &b.public_key(),
        &HandshakeMessage::CorrelatedRequest {
            request: payload(),
            command: None,
        },
    )
    .unwrap()
}
#[test]
fn signed_proof_authenticates_original_context_and_both_endpoints() {
    let a = Keys::generate();
    let b = Keys::generate();
    let c = Keys::generate();
    let proof = request(&a, &b);
    assert_eq!(
        verify_request_proof(&b, &proof, &a.public_key(), &b.public_key()).unwrap(),
        payload()
    );
    assert_eq!(
        verify_request_proof(&a, &proof, &a.public_key(), &b.public_key()).unwrap(),
        payload()
    );
    assert!(verify_request_proof(&b, &proof, &c.public_key(), &b.public_key()).is_err());
    assert!(verify_request_proof(&c, &proof, &a.public_key(), &b.public_key()).is_err());
    let mut changed = proof.clone();
    changed.content.push('x');
    assert!(verify_request_proof(&b, &changed, &a.public_key(), &b.public_key()).is_err());
}
#[test]
fn proof_rejects_signed_wrong_kind_and_ambiguous_recipient_tags() {
    let a = Keys::generate();
    let b = Keys::generate();
    let c = Keys::generate();
    let proof = request(&a, &b);
    let wrong_kind = EventBuilder::new(Kind::TextNote, proof.content.clone())
        .tag(Tag::public_key(b.public_key()))
        .sign_with_keys(&a)
        .unwrap();
    assert!(verify_request_proof(&b, &wrong_kind, &a.public_key(), &b.public_key()).is_err());
    let ambiguous = EventBuilder::new(Kind::EncryptedDirectMessage, proof.content)
        .tag(Tag::public_key(b.public_key()))
        .tag(Tag::public_key(c.public_key()))
        .sign_with_keys(&a)
        .unwrap();
    assert!(verify_request_proof(&b, &ambiguous, &a.public_key(), &b.public_key()).is_err());
}

#[test]
fn legacy_request_and_signed_nonrequest_cannot_be_early_decision_proof() {
    let a = Keys::generate();
    let b = Keys::generate();
    let legacy = prepare_with_keys(
        &a,
        &b.public_key(),
        &HandshakeMessage::PeerRequest {
            from_did: "did:key:fixture".into(),
            version: "old".into(),
            name: None,
            message: None,
        },
    )
    .unwrap();
    assert!(verify_request_proof(&b, &legacy, &a.public_key(), &b.public_key()).is_err());
    let other = prepare_with_keys(
        &a,
        &b.public_key(),
        &HandshakeMessage::PeerReject { reason: None },
    )
    .unwrap();
    assert!(verify_request_proof(&b, &other, &a.public_key(), &b.public_key()).is_err());
    assert_ne!(
        serde_json::to_value(HandshakeMessage::CorrelatedRequest {
            request: payload(),
            command: None
        })
        .unwrap()["type"],
        "peer-request"
    );
    assert!(require_activation()
        .unwrap_err()
        .to_string()
        .contains("POLICY_PENDING"));
}
