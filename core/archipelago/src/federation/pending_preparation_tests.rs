//! These tests launch the actual independent service in a separate UID/PID.
//! They require scripts/test-backend-isolated.sh; no authority mocks or skips.
use super::tests::{command, fixture};
use super::*;
use anyhow::Result;
use nostr_sdk::prelude::*;
use protected_owner::fixture as service_fixture;
use storage_bridge::PreparationFault;

#[tokio::test]
async fn unsigned_command_survives_real_service_restart_without_new_event_identity() {
    let (dir, _, peer) = fixture().await;
    let cmd = command("restart-reservation", &peer);
    service_fixture::stop_after(dir.path(), PreparationFault::AfterUnsigned)
        .await
        .unwrap();
    assert!(prepare_outbound(dir.path(), cmd.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("AfterUnsigned"));
    let before = load_pending_file(dir.path()).await.unwrap();
    assert!(before.protected.is_empty());
    assert!(before.requests.is_empty());
    assert_eq!(before.reservations.len(), 1);
    let unsigned = before.reservations[0].unsigned.clone().unwrap();
    assert!(!dir.path().join(PENDING_FILE).exists());
    service_fixture::restart(dir.path()).await.unwrap();
    let recovered = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(recovered.reservations, before.reservations);
    let mut conflicting = cmd.clone();
    conflicting.payload.message = Some("different".into());
    assert!(prepare_outbound(dir.path(), conflicting).await.is_err());
    let (row, event) = prepare_outbound(dir.path(), cmd.clone()).await.unwrap();
    assert_eq!(Some(event.id), unsigned.id);
    assert_eq!(event.content, unsigned.content);
    assert_eq!(row.id, before.reservations[0].row_id);
    service_fixture::restart(dir.path()).await.unwrap();
    let (again, replay) = prepare_outbound(dir.path(), cmd).await.unwrap();
    assert_eq!(again.id, row.id);
    assert_eq!(
        serde_json::to_vec(&event).unwrap(),
        serde_json::to_vec(&replay).unwrap()
    );
    assert!(load_pending_file(dir.path())
        .await
        .unwrap()
        .reservations
        .is_empty());
}

#[tokio::test]
async fn unsigned_reservations_consume_live_and_resource_budgets_before_crypto() {
    let (dir, _, peer) = fixture().await;
    let mut commands = Vec::new();
    for _ in 0..MAX_PENDING_PER_PUBKEY {
        let cmd = command("resource-reservation", &peer);
        service_fixture::stop_after(dir.path(), PreparationFault::AfterReservation)
            .await
            .unwrap();
        assert!(prepare_outbound(dir.path(), cmd.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("AfterReservation"));
        commands.push(cmd);
    }
    let file = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(resource_slots(&file), MAX_PENDING_PER_PUBKEY);
    assert!(file.reservations.iter().all(|r| r.unsigned.is_none()));
    assert!(file.protected.is_empty());
    assert!(prepare_outbound(dir.path(), command("overflow", &peer))
        .await
        .is_err());
    service_fixture::restart(dir.path()).await.unwrap();
    assert!(
        prepare_outbound(dir.path(), command("overflow-again", &peer))
            .await
            .is_err()
    );
    prepare_outbound(dir.path(), commands.remove(0))
        .await
        .unwrap();
    let file = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(resource_slots(&file), MAX_PENDING_PER_PUBKEY);
    assert_eq!(file.reservations.len(), MAX_PENDING_PER_PUBKEY - 1);
    assert_eq!(file.protected.len(), 1);
}

fn mint_input() -> MintInput {
    let pubkey = "44".repeat(32);
    MintInput {
        did: crate::identity::did_key_from_pubkey_hex(&pubkey).unwrap(),
        pubkey,
        onion: format!("{}.onion", "b".repeat(56)),
        fips_npub: None,
    }
}
async fn mint(dir: &Path, row_id: String, input: MintInput) -> anyhow::Result<String> {
    let decision = std::sync::Arc::new(outbound_decision_guard().await);
    protected_owner::mint_invitation(dir, row_id, input, decision).await
}
async fn inbound(dir: &Path, local: &Keys, peer: &Keys) -> PendingPeerRequest {
    let proof = nostr_handshake::prepare_with_keys(
        peer,
        &local.public_key(),
        &HandshakeMessage::CorrelatedRequest {
            request: command("mint", local).payload,
            command: None,
        },
    )
    .unwrap();
    receive_request(dir, &proof).await.unwrap().unwrap()
}

#[tokio::test]
async fn interrupted_mint_remains_claimed_after_service_and_journal_restart() {
    let (dir, local, peer) = fixture().await;
    let row = inbound(dir.path(), &local, &peer).await;
    service_fixture::stop_after(dir.path(), PreparationFault::AfterMintClaim)
        .await
        .unwrap();
    assert!(mint(dir.path(), row.id.clone(), mint_input())
        .await
        .unwrap_err()
        .to_string()
        .contains("AfterMintClaim"));
    service_fixture::restart(dir.path()).await.unwrap();
    assert!(mint(dir.path(), row.id, mint_input())
        .await
        .unwrap_err()
        .to_string()
        .contains("C01_MINT_RECOVERY_REQUIRED"));
    let file = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(resource_slots(&file), 1);
    let mint = file.protected[0].mint.as_ref().unwrap();
    assert!(mint.attempted);
    assert!(mint.code.is_none());
    assert!(file.protected[0].outbox.is_none());
}

#[tokio::test]
async fn minted_observer_code_is_durable_exact_and_cannot_be_substituted() {
    let (dir, local, peer) = fixture().await;
    let row = inbound(dir.path(), &local, &peer).await;
    let before = service_fixture::bytes(dir.path()).await.unwrap();
    let mut oversized = mint_input();
    oversized.onion = "\"".repeat(12288);
    assert!(mint(dir.path(), row.id.clone(), oversized).await.is_err());
    assert_eq!(before, service_fixture::bytes(dir.path()).await.unwrap());
    assert!(load_pending_file(dir.path()).await.unwrap().protected[0]
        .mint
        .is_none());
    let code = mint(dir.path(), row.id.clone(), mint_input())
        .await
        .unwrap();
    assert_eq!(
        crate::federation::parse_invite(&code).unwrap().trust_level,
        crate::federation::TrustLevel::Observer
    );
    let bytes = service_fixture::bytes(dir.path()).await.unwrap();
    assert!(!bytes
        .windows(code.len())
        .any(|window| window == code.as_bytes()));
    service_fixture::restart(dir.path()).await.unwrap();
    assert_eq!(
        mint(dir.path(), row.id.clone(), mint_input())
            .await
            .unwrap(),
        code
    );
    let mut different = mint_input();
    different.onion = "changed.onion".into();
    assert!(mint(dir.path(), row.id.clone(), different).await.is_err());
    assert!(local_decision(
        dir.path(),
        &row.id,
        PeerDecision::Accept {
            invite_code: "substituted".into()
        }
    )
    .await
    .is_err());
    let event = local_decision(
        dir.path(),
        &row.id,
        PeerDecision::Accept {
            invite_code: code.clone(),
        },
    )
    .await
    .unwrap();
    let (_, _, decision) =
        nostr_handshake::authenticate_decision(&dir.path().join("identity"), &event, false)
            .await
            .unwrap();
    assert_eq!(decision, PeerDecision::Accept { invite_code: code });
}
