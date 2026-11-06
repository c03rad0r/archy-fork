//! Source-only regression additions: UNRUN; no backend execution admission.
use super::tests::{command, fixture};
use super::*;
use crate::nostr_handshake::RpcNameInput;
use nostr_sdk::prelude::*;

fn rpc_command(peer: &Keys, name: Option<&str>, default: Option<&str>) -> Command {
    let mut cmd = command(&uuid::Uuid::new_v4().to_string(), peer);
    cmd.rpc_name = Some(RpcNameInput {
        name: name.map(str::to_owned),
    });
    cmd.payload.name = name.or(default).map(str::to_owned);
    cmd
}

#[tokio::test]
async fn metadata_changes_return_exact_original_event_after_reload() {
    let (dir, _, peer) = fixture().await;
    let original = rpc_command(&peer, None, Some("original default"));
    let (row, event) = prepare_outbound(dir.path(), original.clone())
        .await
        .unwrap();
    // Actual production store reload, not a process-kill durability claim.
    let file = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(file.protected[0].command.as_ref(), Some(&original));
    for name in [Some("changed default"), None, Some("")] {
        let mut retry = original.clone();
        retry.payload.name = name.map(str::to_owned);
        retry.payload.version = "server upgraded".into();
        let (again, replay) = prepare_outbound(dir.path(), retry).await.unwrap();
        assert_eq!(row.id, again.id);
        assert_eq!(
            serde_json::to_vec(&event).unwrap(),
            serde_json::to_vec(&replay).unwrap()
        );
        assert_eq!(
            load_pending_file(dir.path()).await.unwrap().protected[0]
                .command
                .as_ref(),
            Some(&original)
        );
    }
}

#[tokio::test]
async fn explicit_name_survives_upgrade_but_changed_user_inputs_refuse() {
    let (dir, _, peer) = fixture().await;
    let original = rpc_command(&peer, Some("chosen"), Some("ignored default"));
    let (_, event) = prepare_outbound(dir.path(), original.clone())
        .await
        .unwrap();
    let mut retry = original.clone();
    retry.payload.version = "new version".into();
    assert_eq!(
        prepare_outbound(dir.path(), retry).await.unwrap().1.id,
        event.id
    );
    for field in 0..7 {
        let mut changed = original.clone();
        match field {
            0 => changed.payload.message = Some("".into()),
            1 => changed.new_request = false,
            2 => changed.recipient = Keys::generate().public_key().to_hex(),
            3 => changed.payload.from_did = "did:key:different".into(),
            4 => changed.rpc_name = Some(RpcNameInput { name: None }),
            5 => {
                changed.rpc_name = Some(RpcNameInput {
                    name: Some("edited".into()),
                });
                changed.payload.name = Some("edited".into());
            }
            _ => changed.payload.name = Some("inconsistent".into()),
        }
        assert!(
            prepare_outbound(dir.path(), changed).await.is_err(),
            "field {field}"
        );
    }
    // Supplying the old default explicitly is still changed input.
    let omitted = rpc_command(&peer, None, Some("default"));
    prepare_outbound(dir.path(), omitted.clone()).await.unwrap();
    let mut explicit = omitted;
    explicit.rpc_name = Some(RpcNameInput {
        name: Some("default".into()),
    });
    assert!(prepare_outbound(dir.path(), explicit).await.is_err());
}

#[tokio::test]
async fn stored_payload_and_name_provenance_tampering_refuse() {
    let (dir, _, peer) = fixture().await;
    let original = rpc_command(&peer, None, Some("default"));
    prepare_outbound(dir.path(), original.clone())
        .await
        .unwrap();
    let pristine = load_pending_file(dir.path()).await.unwrap();
    for field in 0..4 {
        let mut file: PendingRequestsFile =
            serde_json::from_slice(&serde_json::to_vec(&pristine).unwrap()).unwrap();
        let saved = file.protected[0].command.as_mut().unwrap();
        let mut retry = original.clone();
        match field {
            0 => saved.payload.version = "tampered".into(),
            1 => saved.payload.name = Some("tampered".into()),
            2 => {
                saved.rpc_name = Some(RpcNameInput {
                    name: Some("default".into()),
                });
                retry.rpc_name = saved.rpc_name.clone();
            }
            _ => {
                saved.new_request = false;
                retry.new_request = false;
            }
        }
        protected_owner::fixture::seed(dir.path(), &file)
            .await
            .unwrap();
        assert!(
            prepare_outbound(dir.path(), retry).await.is_err(),
            "field {field}"
        );
    }
}

#[tokio::test]
async fn legacy_commands_stay_strict_and_new_operations_use_new_metadata() {
    let (dir, _, peer) = fixture().await;
    let original = command(&uuid::Uuid::new_v4().to_string(), &peer);
    prepare_outbound(dir.path(), original.clone())
        .await
        .unwrap();
    let mut changed = original.clone();
    changed.payload.version = "new".into();
    assert!(prepare_outbound(dir.path(), changed).await.is_err());
    let mut guessed = original;
    guessed.rpc_name = Some(RpcNameInput { name: None });
    assert!(prepare_outbound(dir.path(), guessed).await.is_err());
    let mut fresh = rpc_command(&peer, None, Some("new default"));
    fresh.payload.version = "new".into();
    let (_, event) = prepare_outbound(dir.path(), fresh.clone()).await.unwrap();
    assert_eq!(
        nostr_handshake::authenticate_request(&dir.path().join("identity"), &event)
            .await
            .unwrap(),
        fresh.payload
    );
    assert!(nostr_handshake::require_activation().is_err());
}
