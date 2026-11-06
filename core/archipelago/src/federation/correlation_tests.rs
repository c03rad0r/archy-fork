//! Production-store regression sources; NOT RUN under source-only admission.
use super::*;
use nostr_sdk::prelude::*;
pub(super) async fn fixture() -> (tempfile::TempDir, Keys, Keys) {
    let dir = tempfile::tempdir().unwrap();
    let a = Keys::generate();
    let b = Keys::generate();
    fs::create_dir_all(dir.path().join("identity"))
        .await
        .unwrap();
    fs::write(
        dir.path().join("identity/nostr_secret"),
        a.secret_key().to_secret_hex(),
    )
    .await
    .unwrap();
    #[cfg(target_os = "linux")]
    protected_owner::fixture::install(dir.path()).await;
    (dir, a, b)
}
pub(super) fn command(key: &str, peer: &Keys) -> Command {
    let mut bytes = *uuid::Uuid::parse_str(key)
        .unwrap_or_else(|_| uuid::Uuid::new_v4())
        .as_bytes();
    let millis = chrono::Utc::now().timestamp_millis().max(0) as u64;
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Command {
        operation_id: uuid::Uuid::from_bytes(bytes).to_string(),
        recipient: peer.public_key().to_hex(),
        new_request: true,
        rpc_name: None,
        payload: RequestPayload {
            from_did: "did:key:a".into(),
            version: "test".into(),
            name: None,
            message: None,
        },
    }
}
pub(super) fn decision(peer: &Keys, local: &Keys, proof: Event, decision: PeerDecision) -> Event {
    crate::nostr_handshake::prepare_with_keys(
        peer,
        &local.public_key(),
        &HandshakeMessage::CorrelatedDecision {
            original_request: proof,
            decision,
        },
    )
    .unwrap()
}
#[tokio::test]
async fn prepared_request_survives_reload_and_identical_retry_but_command_conflicts_refuse() {
    let (dir, _, b) = fixture().await;
    let op = uuid::Uuid::new_v4().to_string();
    let cmd = command(&op, &b);
    let (row, event) = prepare_outbound(dir.path(), cmd.clone()).await.unwrap();
    // No publish occurred: this is the crash-before-publish recovery boundary.
    let (again, retry) = prepare_outbound(dir.path(), cmd.clone()).await.unwrap();
    assert_eq!(row.id, again.id);
    assert_eq!(
        serde_json::to_vec(&event).unwrap(),
        serde_json::to_vec(&retry).unwrap()
    );
    for field in 0..3 {
        let mut changed = cmd.clone();
        match field {
            0 => changed.recipient = Keys::generate().public_key().to_hex(),
            1 => changed.payload.message = Some("changed".into()),
            _ => changed.new_request = false,
        }
        assert!(prepare_outbound(dir.path(), changed).await.is_err());
    }
    let (_, fresh) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    assert_ne!(event.id, fresh.id);
}
#[tokio::test]
async fn delayed_reject_a_does_not_reject_new_b_and_wrong_actor_refuses() {
    let (dir, a, b) = fixture().await;
    let (ar, ae) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    let (br, _) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    let reject = decision(&b, &a, ae.clone(), PeerDecision::Reject { reason: None });
    receive_decision(dir.path(), &reject).await.unwrap();
    assert_eq!(
        find_by_id(dir.path(), &ar.id).await.unwrap().unwrap().state,
        PendingState::Rejected
    );
    assert_eq!(
        find_by_id(dir.path(), &br.id).await.unwrap().unwrap().state,
        PendingState::Sent
    );
    receive_decision(dir.path(), &reject).await.unwrap();
    let forged = decision(
        &Keys::generate(),
        &a,
        ae,
        PeerDecision::Reject { reason: None },
    );
    assert!(receive_decision(dir.path(), &forged).await.is_err());
}
#[tokio::test]
async fn early_cancel_is_durable_and_cannot_consume_new_generation() {
    let (dir, recipient, requester) = fixture().await;
    let msg = HandshakeMessage::CorrelatedRequest {
        request: command("unused", &recipient).payload,
        command: None,
    };
    let proof =
        crate::nostr_handshake::prepare_with_keys(&requester, &recipient.public_key(), &msg)
            .unwrap();
    let cancel = decision(
        &requester,
        &recipient,
        proof.clone(),
        PeerDecision::Cancel { reason: None },
    );
    receive_decision(dir.path(), &cancel).await.unwrap();
    assert!(receive_request(dir.path(), &proof).await.unwrap().is_none());
    let fresh =
        crate::nostr_handshake::prepare_with_keys(&requester, &recipient.public_key(), &msg)
            .unwrap();
    let row = receive_request(dir.path(), &fresh).await.unwrap().unwrap();
    receive_decision(dir.path(), &cancel).await.unwrap();
    assert!(find_by_id(dir.path(), &row.id).await.unwrap().is_some());
    // Save/reload exercises persisted production JSON, not process-kill durability.
    assert!(load_pending_file(dir.path())
        .await
        .unwrap()
        .unknown_cancels
        .iter()
        .any(|r| r.request_id == proof.id.to_hex()));
}
#[tokio::test]
async fn accept_is_claimed_before_effect_and_crash_is_not_silent_reexecution() {
    let (dir, a, b) = fixture().await;
    let (row, proof) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    let invite = decision(
        &b,
        &a,
        proof.clone(),
        PeerDecision::Accept {
            invite_code: "fixture".into(),
        },
    );
    assert!(matches!(
        receive_decision(dir.path(), &invite).await.unwrap(),
        DecisionEffect::Apply { .. }
    ));
    // Simulated lost completion after membership: no second automatic effect.
    assert!(receive_decision(dir.path(), &invite)
        .await
        .unwrap_err()
        .to_string()
        .contains("RECOVERY_REQUIRED"));
    let cancel = decision(&b, &a, proof, PeerDecision::Reject { reason: None });
    assert!(receive_decision(dir.path(), &cancel).await.is_err());
    complete_acceptance(dir.path(), &row.id, &invite.id.to_hex(), "did:key:b")
        .await
        .unwrap();
    assert!(matches!(
        receive_decision(dir.path(), &invite).await.unwrap(),
        DecisionEffect::Recorded
    ));
}
#[tokio::test]
async fn local_cancel_persists_exact_reply_and_refuses_changed_retry() {
    let (dir, _, b) = fixture().await;
    let (row, _) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    let cancel = PeerDecision::Cancel { reason: None };
    let first = local_decision(dir.path(), &row.id, cancel.clone())
        .await
        .unwrap();
    let retry = local_decision(dir.path(), &row.id, cancel).await.unwrap();
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&retry).unwrap()
    );
    assert!(find_by_id(dir.path(), &row.id).await.unwrap().is_none());
    assert!(local_decision(
        dir.path(),
        &row.id,
        PeerDecision::Cancel {
            reason: Some("different".into())
        }
    )
    .await
    .is_err());
}
#[tokio::test]
async fn delayed_accept_a_claims_only_a_and_cannot_consume_b() {
    let (dir, a, b) = fixture().await;
    let (ar, ae) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    let (br, _) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    let accept = decision(
        &b,
        &a,
        ae,
        PeerDecision::Accept {
            invite_code: "fixture".into(),
        },
    );
    let DecisionEffect::Apply { row, .. } = receive_decision(dir.path(), &accept).await.unwrap()
    else {
        panic!("expected exact-generation acceptance");
    };
    assert_eq!(row.id, ar.id);
    assert_eq!(
        find_by_id(dir.path(), &br.id).await.unwrap().unwrap().state,
        PendingState::Sent
    );
    assert!(
        local_decision(dir.path(), &ar.id, PeerDecision::Cancel { reason: None })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn notify_false_never_enters_retry_delivery_and_known_terminal_needs_no_new_slot() {
    let (dir, _, b) = fixture().await;
    let (row, _) = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap();
    let mut file = load_pending_file(dir.path()).await.unwrap();
    // Saturate existing count budget without evicting the prepared generation.
    for i in 0..MAX_REQUEST_RECEIPTS - 1 {
        file.request_receipts.push(RequestReceipt {
            event: InboundRequestEvent {
                id: format!("{i:064x}"),
                created_at: 0,
            },
            sender: format!("{:064x}", 1000000 + i / MAX_REQUEST_RECEIPTS_PER_SENDER),
        });
    }
    protected_owner::fixture::seed(dir.path(), &file)
        .await
        .unwrap();
    let before_refusal = protected_owner::fixture::bytes(dir.path()).await.unwrap();
    let control_path = dir.path().join("federation/protected-pending/control");
    let before_control = tokio::fs::read(&control_path).await.unwrap();
    let refusal = prepare_outbound(dir.path(), command(&uuid::Uuid::new_v4().to_string(), &b))
        .await
        .unwrap_err();
    assert!(
        refusal.to_string().contains("C01_CAPACITY"),
        "expected capacity refusal, got {refusal:#}"
    );
    assert_eq!(
        protected_owner::fixture::bytes(dir.path()).await.unwrap(),
        before_refusal
    );
    assert_eq!(
        tokio::fs::read(&control_path).await.unwrap(),
        before_control
    );
    local_decision_with_notification(
        dir.path(),
        &row.id,
        PeerDecision::Cancel { reason: None },
        false,
    )
    .await
    .unwrap();
    assert!(claim_replies(dir.path()).await.unwrap().is_empty());
    assert_eq!(
        load_pending_file(dir.path())
            .await
            .unwrap()
            .request_receipts
            .len(),
        MAX_REQUEST_RECEIPTS - 1
    );
}

#[tokio::test]
async fn legacy_row_is_visible_but_cannot_grant_protected_approval() {
    let (dir, _, b) = fixture().await;
    protected_owner::fixture::uninstall(dir.path()); // This case explicitly exercises legacy-only history.
    let legacy = insert_inbound(
        dir.path(),
        b.public_key().to_hex(),
        "npub".into(),
        "did:key:b".into(),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(local_decision(
        dir.path(),
        &legacy.id,
        PeerDecision::Accept {
            invite_code: "fixture".into()
        }
    )
    .await
    .unwrap_err()
    .to_string()
    .contains("MIGRATION_REQUIRED"));
    assert_eq!(
        find_by_id(dir.path(), &legacy.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        PendingState::Pending
    );
}

// Initial-publication scheduling regressions: authored UNRUN. These store-level
// controls do not bypass activation or claim RPC/relay qualification.
async fn inbound_approval_fixture(
    data_dir: &Path,
    local: &Keys,
    peer: &Keys,
) -> (PendingPeerRequest, Event) {
    let msg = HandshakeMessage::CorrelatedRequest {
        request: command("approval-backoff", local).payload,
        command: None,
    };
    let proof = crate::nostr_handshake::prepare_with_keys(peer, &local.public_key(), &msg).unwrap();
    let row = receive_request(data_dir, &proof).await.unwrap().unwrap();
    (row, proof)
}

#[tokio::test]
async fn direct_approval_attempt_persists_backoff_and_due_retry_keeps_exact_reply() {
    let (dir, local, peer) = fixture().await;
    let (row, _) = inbound_approval_fixture(dir.path(), &local, &peer).await;
    let event = local_decision(
        dir.path(),
        &row.id,
        PeerDecision::Accept {
            invite_code: "store-only-invite".into(),
        },
    )
    .await
    .unwrap();
    let before = chrono::Utc::now().timestamp();
    record_approval_attempt(dir.path(), &row.id, &event.id.to_hex())
        .await
        .unwrap();
    let after = chrono::Utc::now().timestamp();
    let mut disk = load_pending_file(dir.path()).await.unwrap();
    let record = disk
        .protected
        .iter_mut()
        .find(|r| r.row_id == row.id)
        .unwrap();
    assert_eq!(record.attempts, 1);
    assert!(record.next_attempt >= before + 60 && record.next_attempt <= after + 60);
    assert_eq!(
        serde_json::to_vec(record.outbox.as_ref().unwrap()).unwrap(),
        serde_json::to_vec(&event).unwrap()
    );
    assert!(claim_replies(dir.path()).await.unwrap().is_empty());
    // Deterministic due-time fixture only: no sleep, ACK fabrication, or helper
    // call in the unchanged RPC one-publication oracle.
    record.next_attempt = 0;
    protected_owner::fixture::seed(dir.path(), &disk)
        .await
        .unwrap();
    let retry = claim_replies(dir.path()).await.unwrap();
    assert_eq!(retry.len(), 1);
    assert_eq!(
        serde_json::to_vec(&retry[0]).unwrap(),
        serde_json::to_vec(&event).unwrap()
    );
    assert!(claim_replies(dir.path()).await.unwrap().is_empty());
    let disk = load_pending_file(dir.path()).await.unwrap();
    let record = disk.protected.iter().find(|r| r.row_id == row.id).unwrap();
    assert_eq!(record.attempts, 2);
    let (_, _, decision) = crate::nostr_handshake::authenticate_decision(
        &dir.path().join("identity"),
        record.outbox.as_ref().unwrap(),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        decision,
        PeerDecision::Accept {
            invite_code: "store-only-invite".into()
        }
    );
}

#[tokio::test]
async fn direct_approval_attempt_does_not_claim_another_prepared_generation() {
    let (dir, local, peer) = fixture().await;
    let (a, _) = inbound_approval_fixture(dir.path(), &local, &peer).await;
    let (b, _) = inbound_approval_fixture(dir.path(), &local, &peer).await;
    let ae = local_decision(
        dir.path(),
        &a.id,
        PeerDecision::Accept {
            invite_code: "a".into(),
        },
    )
    .await
    .unwrap();
    let be = local_decision(
        dir.path(),
        &b.id,
        PeerDecision::Accept {
            invite_code: "b".into(),
        },
    )
    .await
    .unwrap();
    record_approval_attempt(dir.path(), &a.id, &ae.id.to_hex())
        .await
        .unwrap();
    let disk = load_pending_file(dir.path()).await.unwrap();
    let b_record = disk.protected.iter().find(|r| r.row_id == b.id).unwrap();
    assert_eq!(b_record.attempts, 0);
    assert_eq!(b_record.next_attempt, 0);
    // A crash after preparing B but before a publication claim must not strand B.
    let retry = claim_replies(dir.path()).await.unwrap();
    assert_eq!(retry.len(), 1);
    assert_eq!(
        serde_json::to_vec(&retry[0]).unwrap(),
        serde_json::to_vec(&be).unwrap()
    );
    assert!(claim_replies(dir.path()).await.unwrap().is_empty());
}

#[tokio::test]
async fn explicit_approval_attempt_remains_allowed_during_backoff_without_resigning() {
    let (dir, local, peer) = fixture().await;
    let (row, _) = inbound_approval_fixture(dir.path(), &local, &peer).await;
    let decision = PeerDecision::Accept {
        invite_code: "manual".into(),
    };
    let event = local_decision(dir.path(), &row.id, decision.clone())
        .await
        .unwrap();
    record_approval_attempt(dir.path(), &row.id, &event.id.to_hex())
        .await
        .unwrap();
    assert!(claim_replies(dir.path()).await.unwrap().is_empty());
    let retry = local_decision(dir.path(), &row.id, decision).await.unwrap();
    record_approval_attempt(dir.path(), &row.id, &retry.id.to_hex())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_vec(&retry).unwrap(),
        serde_json::to_vec(&event).unwrap()
    );
    assert!(claim_replies(dir.path()).await.unwrap().is_empty());
    let disk = load_pending_file(dir.path()).await.unwrap();
    let record = disk.protected.iter().find(|r| r.row_id == row.id).unwrap();
    assert_eq!(record.attempts, 2);
    assert_eq!(
        find_by_id(dir.path(), &row.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        PendingState::Approved
    );
}

#[tokio::test]
async fn direct_approval_attempt_refuses_wrong_generation_event_or_nonapproval_without_mutation() {
    for case in [
        "missing-row",
        "wrong-event",
        "unprepared",
        "silent",
        "rejected",
    ] {
        let (dir, local, peer) = fixture().await;
        let (row, _) = inbound_approval_fixture(dir.path(), &local, &peer).await;
        let event_id = if case == "unprepared" {
            "00".repeat(32)
        } else {
            let decision = if case == "rejected" {
                PeerDecision::Reject { reason: None }
            } else {
                PeerDecision::Accept {
                    invite_code: "fixture".into(),
                }
            };
            local_decision_with_notification(dir.path(), &row.id, decision, case != "silent")
                .await
                .unwrap()
                .id
                .to_hex()
        };
        let before = serde_json::to_vec(&load_pending_file(dir.path()).await.unwrap()).unwrap();
        let id = if case == "missing-row" {
            "missing-row"
        } else {
            &row.id
        };
        let claimed_id = if case == "wrong-event" {
            "00".repeat(32)
        } else {
            event_id
        };
        let error = record_approval_attempt(dir.path(), id, &claimed_id)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            if case == "missing-row" {
                "Generation missing"
            } else {
                "Approval publication mismatch"
            },
            "{case}"
        );
        assert_eq!(
            serde_json::to_vec(&load_pending_file(dir.path()).await.unwrap()).unwrap(),
            before,
            "{case}"
        );
    }
}
