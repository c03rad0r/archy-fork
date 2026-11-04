//! D4 regression sources: UNRUN (backend execution not admitted).
use super::tests::{command, decision, fixture};
use super::*;
use nostr_sdk::prelude::*;

#[test]
fn command_key_cannot_renew_its_original_horizon_after_gc() {
    let peer = Keys::generate();
    let cmd = command(&uuid::Uuid::new_v4().to_string(), &peer);
    let c = command_created_at(&cmd.operation_id).unwrap();
    assert!(command_valid_at(&cmd, c).is_ok());
    assert!(command_valid_at(&cmd, c + REQUEST_HORIZON).is_ok());
    // No map lookup: absence after GC cannot reset the timestamp in the key.
    assert!(command_valid_at(&cmd, c + REQUEST_HORIZON + 301).is_err());
    assert!(command_valid_at(&cmd, c - 1).is_err());
    assert!(command_created_at(&uuid::Uuid::new_v4().to_string()).is_err());
}

#[tokio::test]
async fn absent_retry_intent_refuses_without_creating_generation() {
    let (dir, _, peer) = fixture().await;
    let mut cmd = command(&uuid::Uuid::new_v4().to_string(), &peer);
    cmd.new_request = false;
    assert!(prepare_outbound(dir.path(), cmd).await.is_err());
    assert!(load_pending_file(dir.path())
        .await
        .unwrap()
        .protected
        .is_empty());
}

#[tokio::test]
async fn outbound_live_cap_counts_remote_not_local_signer() {
    let (dir, _, peer) = fixture().await;
    for _ in 0..5 {
        prepare_outbound(
            dir.path(),
            command(&uuid::Uuid::new_v4().to_string(), &peer),
        )
        .await
        .unwrap();
    }
    assert!(prepare_outbound(
        dir.path(),
        command(&uuid::Uuid::new_v4().to_string(), &peer)
    )
    .await
    .is_err());
    let other = Keys::generate();
    prepare_outbound(
        dir.path(),
        command(&uuid::Uuid::new_v4().to_string(), &other),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn unknown_cancel_uses_independent_compact_pool_and_keeps_first_terminal() {
    let (dir, local, peer) = fixture().await;
    for _ in 0..16 {
        let msg = HandshakeMessage::CorrelatedRequest {
            request: command(&uuid::Uuid::new_v4().to_string(), &local).payload,
            command: None,
        };
        let proof =
            crate::nostr_handshake::prepare_with_keys(&peer, &local.public_key(), &msg).unwrap();
        let cancel = decision(
            &peer,
            &local,
            proof.clone(),
            PeerDecision::Cancel { reason: None },
        );
        receive_decision(dir.path(), &cancel).await.unwrap();
        receive_decision(dir.path(), &cancel).await.unwrap();
        assert!(receive_request(dir.path(), &proof).await.unwrap().is_none());
        let conflict = decision(
            &peer,
            &local,
            proof,
            PeerDecision::Cancel {
                reason: Some("different".into()),
            },
        );
        assert!(receive_decision(dir.path(), &conflict).await.is_err());
    }
    let file = load_pending_file(dir.path()).await.unwrap();
    assert!(file.protected.is_empty());
    assert_eq!(file.unknown_cancels.len(), 16);
    assert!(file
        .unknown_cancels
        .iter()
        .all(|r| serde_json::to_vec(r).unwrap().len() <= 2048));
    let proof = crate::nostr_handshake::prepare_with_keys(
        &peer,
        &local.public_key(),
        &HandshakeMessage::CorrelatedRequest {
            request: command(&uuid::Uuid::new_v4().to_string(), &local).payload,
            command: None,
        },
    )
    .unwrap();
    assert!(receive_decision(
        dir.path(),
        &decision(&peer, &local, proof, PeerDecision::Cancel { reason: None })
    )
    .await
    .is_err());
    // Unknown saturation cannot borrow or prevent an independently available known slot.
    prepare_outbound(
        dir.path(),
        command(&uuid::Uuid::new_v4().to_string(), &peer),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn terminal_payload_still_reserves_resource_slot() {
    let (dir, _, peer) = fixture().await;
    let (row, _) = prepare_outbound(
        dir.path(),
        command(&uuid::Uuid::new_v4().to_string(), &peer),
    )
    .await
    .unwrap();
    local_decision_with_notification(
        dir.path(),
        &row.id,
        PeerDecision::Cancel { reason: None },
        false,
    )
    .await
    .unwrap();
    let mut file = load_pending_file(dir.path()).await.unwrap();
    let terminal = file.protected[0].clone();
    file.protected.resize(MAX_RESOURCE_SLOTS, terminal);
    assert!(reserve(&file, &Keys::generate().public_key().to_hex()).is_err());
    assert_eq!(resource_slots(&file), MAX_RESOURCE_SLOTS);
    file.protected.push(file.protected[0].clone());
    assert!(check_accounting(&file).is_err());
}

#[test]
fn exact_original_horizon_is_inclusive_and_checked() {
    assert!(request_valid_at(1, 1 + REQUEST_HORIZON).is_ok());
    assert!(request_valid_at(1, 2 + REQUEST_HORIZON).is_err());
    assert!(request_valid_at(2, 1).is_err());
    assert!(request_valid_at(u64::MAX - REQUEST_HORIZON, u64::MAX).is_err());
}

#[tokio::test]
async fn approval_eligibility_is_exact_and_refuses_removed_member_or_wrong_state() {
    let (dir, local, peer) = fixture().await;
    let msg = HandshakeMessage::CorrelatedRequest {
        request: command(&uuid::Uuid::new_v4().to_string(), &local).payload,
        command: None,
    };
    let proof =
        crate::nostr_handshake::prepare_with_keys(&peer, &local.public_key(), &msg).unwrap();
    let mut row = receive_request(dir.path(), &proof).await.unwrap().unwrap();
    assert!(approval_eligible(&row, &proof, false, false, false).is_ok());
    assert!(approval_eligible(&row, &proof, true, false, false).is_err());
    assert!(approval_eligible(&row, &proof, false, true, false).is_err());
    assert!(approval_eligible(&row, &proof, false, false, true).is_err());
    row.state = PendingState::Approved;
    assert!(approval_eligible(&row, &proof, false, false, true).is_ok());
    row.source_event_id = Some("not-the-signed-event".into());
    assert!(approval_eligible(&row, &proof, false, false, true).is_err());
}

#[tokio::test]
async fn command_origin_and_intent_are_authenticated_inside_encryption() {
    let (dir, _, peer) = fixture().await;
    let cmd = command(&uuid::Uuid::new_v4().to_string(), &peer);
    let (_, proof) = prepare_outbound(dir.path(), cmd.clone()).await.unwrap();
    let origin = command_created_at(&cmd.operation_id).unwrap();
    crate::nostr_handshake::verify_command_binding(
        &dir.path().join("identity"),
        &proof,
        &cmd.operation_id,
        true,
        origin,
        None,
    )
    .await
    .unwrap();
    assert!(crate::nostr_handshake::verify_command_binding(
        &dir.path().join("identity"),
        &proof,
        &cmd.operation_id,
        false,
        origin,
        None
    )
    .await
    .is_err());
    assert!(crate::nostr_handshake::verify_command_binding(
        &dir.path().join("identity"),
        &proof,
        &cmd.operation_id,
        true,
        origin + 1,
        None
    )
    .await
    .is_err());
    assert!(!serde_json::to_string(&proof)
        .unwrap()
        .contains(&cmd.operation_id));
}

#[tokio::test]
async fn old_command_refuses_with_absent_post_gc_binding() {
    let (dir, _, peer) = fixture().await;
    let mut cmd = command(&uuid::Uuid::new_v4().to_string(), &peer);
    let mut bytes = *uuid::Uuid::parse_str(&cmd.operation_id).unwrap().as_bytes();
    // Original origin remains in the key; simulate an absent safely-GCed store.
    bytes[..6].copy_from_slice(&1000_u64.to_be_bytes()[2..]);
    cmd.operation_id = uuid::Uuid::from_bytes(bytes).to_string();
    assert!(prepare_outbound(dir.path(), cmd)
        .await
        .unwrap_err()
        .to_string()
        .contains("C01_EXPIRED"));
    assert!(load_pending_file(dir.path())
        .await
        .unwrap()
        .protected
        .is_empty());
}

#[tokio::test]
async fn oversize_payload_refuses_before_persisting_or_signing() {
    let (dir, _, peer) = fixture().await;
    let mut cmd = command(&uuid::Uuid::new_v4().to_string(), &peer);
    cmd.payload.message = Some("\"".repeat(4096));
    assert!(prepare_outbound(dir.path(), cmd).await.is_err());
    assert!(load_pending_file(dir.path())
        .await
        .unwrap()
        .protected
        .is_empty());
}
