//! Authored before resolver implementation; UNRUN (source-only admission).
use super::tests::{command, fixture};
use super::*;
use nostr_sdk::prelude::*;
use protected_owner::fixture as protected_fixture;

fn original(peer: &Keys, name: Option<&str>, message: Option<&str>) -> Command {
    let mut c = command(&uuid::Uuid::new_v4().to_string(), peer);
    c.rpc_name = Some(nostr_handshake::RpcNameInput {
        name: name.map(str::to_owned),
    });
    c.payload.name = name.or(Some("retained default")).map(str::to_owned);
    c.payload.message = message.map(str::to_owned);
    c
}

#[tokio::test]
async fn retained_lookup_returns_exact_projection_row_and_signed_event_without_write() {
    for name in [None, Some(""), Some("retained default"), Some("chosen")] {
        for message in [None, Some(""), Some("message")] {
            let (dir, _, peer) = fixture().await;
            let c = original(&peer, name, message);
            let (row, event) = prepare_outbound(dir.path(), c.clone()).await.unwrap();
            let before = protected_fixture::bytes(dir.path()).await.unwrap();
            let (saved, actual_row, actual_event) =
                resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did)
                    .await
                    .unwrap();
            assert_eq!(saved, c);
            assert_eq!(
                serde_json::to_vec(&actual_row).unwrap(),
                serde_json::to_vec(&row).unwrap()
            );
            assert_eq!(
                serde_json::to_vec(&actual_event).unwrap(),
                serde_json::to_vec(&event).unwrap()
            );
            assert_eq!(before, protected_fixture::bytes(dir.path()).await.unwrap());
        }
    }
}

#[tokio::test]
async fn absent_malformed_and_noncanonical_references_never_create() {
    let (dir, _, peer) = fixture().await;
    let c = original(&peer, None, None);
    for key in [
        &c.operation_id,
        "not-an-operation",
        "019ABC00-0000-7000-8000-000000000000",
    ] {
        assert!(
            resolve_retained_outbound(dir.path(), key, &c.payload.from_did)
                .await
                .is_err()
        );
        assert!(!dir.path().join(PENDING_FILE).exists());
    }
    fs::create_dir_all(dir.path().join("federation"))
        .await
        .unwrap();
    protected_fixture::uninstall(dir.path()); // Separate legacy-loader corruption case.
    fs::write(dir.path().join(PENDING_FILE), b"{damaged")
        .await
        .unwrap();
    assert!(
        resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read(dir.path().join(PENDING_FILE)).await.unwrap(),
        b"{damaged"
    );
}

#[tokio::test]
async fn damaged_ambiguous_legacy_or_terminal_binding_refuses_without_repair() {
    let (dir, _, peer) = fixture().await;
    let c = original(&peer, None, None);
    prepare_outbound(dir.path(), c.clone()).await.unwrap();
    let pristine = serde_json::to_vec(&load_pending_file(dir.path()).await.unwrap()).unwrap();
    for case in 0..23 {
        let mut file: PendingRequestsFile = serde_json::from_slice(&pristine).unwrap();
        match case {
            0 => file.protected[0].command = None,
            1 => file.protected[0].command.as_mut().unwrap().rpc_name = None,
            2 => file.protected[0].command.as_mut().unwrap().new_request = false,
            3 => file.protected[0].command.as_mut().unwrap().payload.version = "edited".into(),
            4 => file.protected[0].command.as_mut().unwrap().payload.name = None,
            5 => file.protected[0].command.as_mut().unwrap().payload.message = Some("".into()),
            6 => {
                file.protected[0].command.as_mut().unwrap().recipient =
                    Keys::generate().public_key().to_hex()
            }
            7 => {
                file.protected[0].command.as_mut().unwrap().rpc_name =
                    Some(nostr_handshake::RpcNameInput {
                        name: Some("retained default".into()),
                    })
            }
            8 => file.protected[0].outbound = false,
            9 => file.protected[0].terminal = Some(Terminal::Accepted),
            10 => file.requests.clear(),
            11 => file.requests[0].state = PendingState::Approved,
            12 => file.requests[0].source_event_id = None,
            13 => file.requests[0].message = Some("".into()),
            14 => file.requests[0].from_nostr_pubkey = Keys::generate().public_key().to_hex(),
            15 => {
                let duplicate = file.requests[0].clone();
                file.requests.push(duplicate);
            }
            16 => {
                let duplicate = file.protected[0].clone();
                file.protected.push(duplicate);
            }
            17 => {
                let mut alias = file.protected[0].clone();
                alias.command = None;
                file.protected.push(alias);
            }
            18 => file.protected[0].decision_id = Some("unexpected".into()),
            19 => file.requests[0].from_name = Some("unexpected".into()),
            20 => file.requests[0].from_did = "did:key:unexpected".into(),
            21 => {
                let mut alias = file.requests[0].clone();
                alias.id = "alias".into();
                file.requests.push(alias);
            }
            _ => file.protected[0].proof.content.push('x'),
        }
        protected_fixture::seed(dir.path(), &file).await.unwrap();
        let before = protected_fixture::bytes(dir.path()).await.unwrap();
        assert!(
            resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did)
                .await
                .is_err(),
            "case {case}"
        );
        assert_eq!(
            before,
            protected_fixture::bytes(dir.path()).await.unwrap(),
            "case {case}"
        );
    }
}

#[tokio::test]
async fn changed_did_or_local_signer_refuses() {
    let (dir, _, peer) = fixture().await;
    let c = original(&peer, None, None);
    prepare_outbound(dir.path(), c.clone()).await.unwrap();
    for did in ["", "did:key:changed"] {
        assert!(resolve_retained_outbound(dir.path(), &c.operation_id, did)
            .await
            .is_err());
    }
    fs::write(
        dir.path().join("identity/nostr_secret"),
        Keys::generate().secret_key().to_secret_hex(),
    )
    .await
    .unwrap();
    assert!(
        resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn foreign_node_proof_even_if_locally_decryptable_refuses() {
    let (dir, local, peer) = fixture().await;
    // Positive control: the same resolver accepts an ordinary local-signed tuple.
    let local_command = original(&peer, None, None);
    let (local_row, local_event) = prepare_outbound(dir.path(), local_command.clone())
        .await
        .unwrap();
    let before = protected_fixture::bytes(dir.path()).await.unwrap();
    let (saved, row, event) = resolve_retained_outbound(
        dir.path(),
        &local_command.operation_id,
        &local_command.payload.from_did,
    )
    .await
    .unwrap();
    assert_eq!(saved, local_command);
    assert_eq!(
        serde_json::to_vec(&row).unwrap(),
        serde_json::to_vec(&local_row).unwrap()
    );
    assert_eq!(event, local_event);
    assert_eq!(before, protected_fixture::bytes(dir.path()).await.unwrap());

    // Synthetic retained corruption, NOT a permitted local outbound command:
    // foreign signer -> local recipient. Keep every unsigned row/command field
    // coherent with that envelope so recipient/row checks cannot mask the signer.
    let (foreign_dir, foreign, _) = fixture().await;
    assert_ne!(foreign.public_key(), local.public_key());
    let foreign_command = original(&local, None, None);
    let origin = command_created_at(&foreign_command.operation_id).unwrap();
    let foreign_event = nostr_handshake::prepare_command_request(
        &foreign_dir.path().join("identity"),
        &foreign_command.recipient,
        &foreign_command.payload,
        &foreign_command.operation_id,
        origin,
        foreign_command.rpc_name.as_ref(),
    )
    .await
    .unwrap();
    assert_eq!(foreign_event.pubkey, foreign.public_key());
    assert_ne!(foreign_event.pubkey, local.public_key());
    assert_eq!(
        nostr_handshake::envelope_recipient(&foreign_event).unwrap(),
        local.public_key()
    );
    assert_eq!(foreign_event.created_at.as_u64(), origin);
    // Positive crypto controls: full binding verifies under the actual author,
    // and the node can authenticate/decrypt the exact retained request payload.
    nostr_handshake::verify_command_binding(
        &foreign_dir.path().join("identity"),
        &foreign_event,
        &foreign_command.operation_id,
        foreign_command.new_request,
        origin,
        foreign_command.rpc_name.as_ref(),
    )
    .await
    .unwrap();
    assert_eq!(
        nostr_handshake::authenticate_request(&dir.path().join("identity"), &foreign_event)
            .await
            .unwrap(),
        foreign_command.payload
    );
    command_valid_at(
        &foreign_command,
        chrono::Utc::now().timestamp().max(0) as u64,
    )
    .unwrap();
    admit_time(&foreign_event).unwrap();
    let foreign_row = new_row(&foreign_event, &foreign_command.payload, true).unwrap();
    let mut file = PendingRequestsFile::default();
    file.protected.push(generation(
        foreign_event,
        foreign_row.id.clone(),
        true,
        Some(foreign_command.clone()),
    ));
    file.requests.push(foreign_row);
    check_accounting(&file).unwrap();
    protected_fixture::seed(dir.path(), &file).await.unwrap();
    let before = protected_fixture::bytes(dir.path()).await.unwrap();
    let error = resolve_retained_outbound(
        dir.path(),
        &foreign_command.operation_id,
        &foreign_command.payload.from_did,
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Command must be signed by local identity"
    );
    assert_eq!(before, protected_fixture::bytes(dir.path()).await.unwrap());
}

#[tokio::test]
async fn retained_signer_fixture_controls_distinguish_earlier_binding_refusals() {
    let (dir, local, peer) = fixture().await;
    let c = original(&peer, None, None);
    prepare_outbound(dir.path(), c.clone()).await.unwrap();
    let pristine = serde_json::to_vec(&load_pending_file(dir.path()).await.unwrap()).unwrap();

    // Deliberately break only the visible row's recipient. This must NOT be
    // counted as signer enforcement even though the resolver rejects it.
    let mut file: PendingRequestsFile = serde_json::from_slice(&pristine).unwrap();
    file.requests[0].from_nostr_pubkey = local.public_key().to_hex();
    protected_fixture::seed(dir.path(), &file).await.unwrap();
    let before = protected_fixture::bytes(dir.path()).await.unwrap();
    let error = resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Retained command/proof/row mismatch");
    assert_eq!(before, protected_fixture::bytes(dir.path()).await.unwrap());

    // Keep row/command recipient coherent with each other, but not the signed
    // envelope. Authentication succeeds; the earlier envelope-binding gate fails.
    let mut file: PendingRequestsFile = serde_json::from_slice(&pristine).unwrap();
    file.protected[0].command.as_mut().unwrap().recipient = local.public_key().to_hex();
    file.requests[0].from_nostr_pubkey = local.public_key().to_hex();
    file.requests[0].from_nostr_npub = local.public_key().to_bech32().unwrap();
    protected_fixture::seed(dir.path(), &file).await.unwrap();
    let before = protected_fixture::bytes(dir.path()).await.unwrap();
    let error = resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Retained command/proof mismatch");
    assert_eq!(before, protected_fixture::bytes(dir.path()).await.unwrap());
}

#[tokio::test]
async fn expired_signed_original_refuses_and_activation_stays_closed() {
    let (dir, _, peer) = fixture().await;
    let mut c = original(&peer, None, None);
    let mut bytes = *uuid::Uuid::parse_str(&c.operation_id).unwrap().as_bytes();
    let old = (chrono::Utc::now().timestamp().max(0) as u64 - REQUEST_HORIZON - 60) * 1000;
    bytes[..6].copy_from_slice(&old.to_be_bytes()[2..]);
    c.operation_id = uuid::Uuid::from_bytes(bytes).to_string();
    let event = nostr_handshake::prepare_command_request(
        &dir.path().join("identity"),
        &c.recipient,
        &c.payload,
        &c.operation_id,
        command_created_at(&c.operation_id).unwrap(),
        c.rpc_name.as_ref(),
    )
    .await
    .unwrap();
    let row = new_row(&event, &c.payload, true).unwrap();
    let mut file = PendingRequestsFile::default();
    file.protected
        .push(generation(event, row.id.clone(), true, Some(c.clone())));
    file.requests.push(row);
    protected_fixture::seed(dir.path(), &file).await.unwrap();
    assert!(
        resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did)
            .await
            .is_err()
    );
    assert!(nostr_handshake::require_activation().is_err());
}

#[tokio::test]
async fn retained_lookup_waits_for_store_owner_then_reads_the_committed_state() {
    let (dir, _, peer) = fixture().await;
    let c = original(&peer, None, None);
    prepare_outbound(dir.path(), c.clone()).await.unwrap();
    let guard = PENDING_STORE_LOCK.lock().await;
    let lookup = resolve_retained_outbound(dir.path(), &c.operation_id, &c.payload.from_did);
    tokio::pin!(lookup);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut lookup)
            .await
            .is_err()
    );
    let mut file = load_pending_file(dir.path()).await.unwrap();
    file.protected[0].terminal = Some(Terminal::Cancelled);
    protected_fixture::seed(dir.path(), &file).await.unwrap();
    drop(guard);
    assert!(lookup.await.is_err());
}
