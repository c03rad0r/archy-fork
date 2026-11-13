//! Additional removal lifecycle RPC regression; included only by test module.
use super::*;

#[tokio::test]
async fn removed_peer_cannot_be_reintroduced_by_delayed_valid_signed_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let relay = Relay::new(true).await;
    let (handler, token) = handler(dir.path(), Some(&relay.url)).await;
    let (row, proof) = outbound(dir.path(), &keys("22")).await;
    let peer = serde_json::from_value(json!({"did":did(),"pubkey":remote_pubkey(),
        "onion":format!("{}.onion","b".repeat(56)),"trust_level":"observer",
        "added_at":chrono::Utc::now().to_rfc3339()}))
    .unwrap();
    crate::federation::save_nodes(dir.path(), &[peer])
        .await
        .unwrap();
    write_role(dir.path(), crate::auth::UserRole::Admin).await;
    let csrf = crate::api::rpc::derive_csrf_token(&token).await.unwrap();
    let (status, body) = http_rpc(
        &handler,
        Some(&token),
        Some(&csrf),
        "federation.remove-node",
        json!({"did":did()}),
    )
    .await;
    assert_eq!(status, hyper::StatusCode::OK);
    assert!(body["error"].is_null());
    assert_eq!(body["result"]["removed"], true);
    no_membership(dir.path()).await;
    let accept = decision(
        &keys("22"),
        &keys("11"),
        &proof,
        PeerDecision::Accept {
            invite_code: encode_invite(&invite_payload(None)),
        },
    );
    // Authenticate the positive signed envelope against the ACTUAL wire verifier
    // before the removal check: neither a broken signature nor a random sender
    // is allowed to explain non-reintroduction.
    let (authenticated, _, action) =
        wire::authenticate_decision(&dir.path().join("identity"), &accept, true)
            .await
            .unwrap();
    assert_eq!(authenticated.id, proof.id);
    assert!(matches!(action, PeerDecision::Accept { .. }));
    relay.deliver(vec![accept]);
    let error = poll(&handler)
        .await
        .expect_err("delivered signed acceptance must reach the exact removed-peer recovery path");
    // Exact outcome rejects POLICY_PENDING, transport outage/empty poll, bad
    // signatures and unrelated errors rather than treating them as removal proof.
    assert_eq!(
        error.to_string(),
        "C01_ACCEPTANCE_RECOVERY_REQUIRED: peer removed; no new grant"
    );
    assert_eq!(
        journal::recovery_required(dir.path()).await.unwrap(),
        vec![row.id.clone()]
    );
    no_membership(dir.path()).await;
    assert!(crate::federation::load_removed_dids(dir.path())
        .await
        .unwrap()
        .contains(&did()));
    assert_eq!(
        row_state(dir.path(), &row.id).await,
        Some(PendingState::Sent)
    );
}

#[tokio::test]
async fn cancel_default_notify_true_publishes_signed_correlated_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let relay = Relay::new(true).await;
    let (handler, _) = handler(dir.path(), Some(&relay.url)).await;
    let (row, proof) = outbound(dir.path(), &keys("22")).await;
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        handler.handle_federation_cancel_request(Some(json!({"id":row.id}))),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result["cancelled"], true);
    assert_eq!(result["notified"], true);
    assert_eq!(result["delivery_pending"], false);
    let events = relay.events();
    assert_eq!(events.len(), 1);
    let (authenticated, _, action) =
        wire::authenticate_decision(&dir.path().join("identity"), &events[0], false)
            .await
            .unwrap();
    assert_eq!(authenticated.id, proof.id);
    assert!(matches!(action, PeerDecision::Cancel { reason: None }));
    assert_eq!(row_state(dir.path(), &row.id).await, None);
}

#[tokio::test]
async fn fresh_peer_list_bypasses_cached_membership_after_removal() {
    let dir = tempfile::tempdir().unwrap();
    let (handler, token) = handler(dir.path(), None).await;
    let peer = serde_json::from_value(json!({"did":did(),"pubkey":remote_pubkey(),
        "onion":format!("{}.onion","b".repeat(56)),"trust_level":"observer",
        "added_at":chrono::Utc::now().to_rfc3339()}))
    .unwrap();
    crate::federation::save_nodes(dir.path(), &[peer])
        .await
        .unwrap();
    let (_, cached) = http_rpc(
        &handler,
        Some(&token),
        None,
        "federation.list-nodes",
        json!({}),
    )
    .await;
    assert_eq!(cached["result"]["nodes"].as_array().unwrap().len(), 1);
    crate::federation::save_nodes(dir.path(), &[])
        .await
        .unwrap();
    let (_, fresh) = http_rpc(
        &handler,
        Some(&token),
        None,
        "federation.list-nodes",
        json!({"fresh":true}),
    )
    .await;
    assert!(fresh["error"].is_null());
    assert!(fresh["result"]["nodes"].as_array().unwrap().is_empty());
}
