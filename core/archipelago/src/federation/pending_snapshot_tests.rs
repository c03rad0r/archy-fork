//! Authored integration-unit tests; execution requires separately admitted Rust owner.
use super::*;
use nostr_sdk::prelude::*;

async fn journal() -> (tempfile::TempDir, Keys, Keys, PendingRequestsFile) {
    let (dir, local, peer) = super::super::tests::fixture().await;
    let command = super::super::tests::command("mapper", &peer);
    prepare_outbound(dir.path(), command).await.unwrap();
    let file = load_pending_file(dir.path()).await.unwrap();
    (dir, local, peer, file)
}
fn copy(file: &PendingRequestsFile) -> PendingRequestsFile {
    serde_json::from_value(serde_json::to_value(file).unwrap()).unwrap()
}
fn equivalent(a: &PendingRequestsFile, b: &PendingRequestsFile) {
    assert_eq!(
        serde_json::to_value(a).unwrap(),
        serde_json::to_value(b).unwrap()
    );
}

#[tokio::test]
async fn exact_mixed_journal_roundtrip_preserves_order_and_all_fields() {
    let (_dir, local, peer, mut file) = journal().await;
    let mut legacy = file.requests[0].clone();
    legacy.id = "legacy-history".into();
    legacy.source_event_id = None;
    legacy.message = Some("escaped \"quoted\" \\ newline\n unicode 雪".into());
    legacy.state = PendingState::Expired;
    file.requests.insert(0, legacy);
    file.request_receipts.push(RequestReceipt {
        event: InboundRequestEvent {
            id: "ab".repeat(32),
            created_at: 1,
        },
        sender: peer.public_key().to_hex(),
    });
    file.unknown_cancels.push(UnknownCancel {
        request_id: "cd".repeat(32),
        requester: peer.public_key().to_hex(),
        recipient: local.public_key().to_hex(),
        created_at: 2,
        decision_id: "ef".repeat(32),
    });
    let snapshot = to_snapshot(&file, &local.public_key().to_hex()).unwrap();
    assert_eq!(snapshot.known.len(), 2);
    assert_eq!(snapshot.payloads.len(), 1);
    assert_eq!(snapshot.unknown.len(), 1);
    assert!(snapshot.payloads[0]["generation"]["proof"].is_object());
    assert_eq!(snapshot.known[0]["retain_until"], 2_592_301_u64);
    assert_eq!(snapshot.unknown[0]["retain_until"], 2_592_302_u64);
    assert_eq!(snapshot.payloads[0]["future_bytes"], 26624);
    let restored = from_snapshot(snapshot, &local.public_key().to_hex()).unwrap();
    equivalent(&file, &restored);
}

#[tokio::test]
async fn terminal_recovery_and_retry_resources_are_never_released() {
    let (dir, local, peer, file) = journal().await;
    let row_id = file.protected[0].row_id.clone();
    local_decision_with_notification(
        dir.path(),
        &row_id,
        PeerDecision::Cancel { reason: None },
        false,
    )
    .await
    .unwrap();
    let mut cancelled = load_pending_file(dir.path()).await.unwrap();
    cancelled.protected[0].attempts = 19;
    cancelled.protected[0].next_attempt = i64::MAX;
    let snapshot = to_snapshot(&cancelled, &local.public_key().to_hex()).unwrap();
    assert_eq!(snapshot.payloads.len(), 1);
    assert_eq!(snapshot.payloads[0]["future_bytes"], 0);
    equivalent(
        &cancelled,
        &from_snapshot(snapshot, &local.public_key().to_hex()).unwrap(),
    );
    for terminal in [Terminal::Accepting, Terminal::Accepted, Terminal::Rejected] {
        let mut candidate = copy(&file);
        candidate.protected[0].terminal = Some(terminal);
        candidate.protected[0].decision_id = Some("11".repeat(32));
        candidate.requests[0].state = PendingState::Expired;
        let snapshot = to_snapshot(&candidate, &local.public_key().to_hex()).unwrap();
        assert_eq!(snapshot.payloads.len(), 1);
        assert_eq!(snapshot.payloads[0]["future_bytes"], 26624);
        equivalent(
            &candidate,
            &from_snapshot(snapshot, &local.public_key().to_hex()).unwrap(),
        );
    }
    assert!(to_snapshot(&file, &peer.public_key().to_hex()).is_err());
}

#[tokio::test]
async fn ambiguous_ownership_identity_and_retention_overflow_refuse() {
    let (_dir, local, peer, file) = journal().await;
    let key = local.public_key().to_hex();
    for mutation in 0..10 {
        let mut bad = copy(&file);
        match mutation {
            0 => bad.requests.push(bad.requests[0].clone()),
            1 => bad.protected.push(bad.protected[0].clone()),
            2 => bad.requests[0].source_event_id = None,
            3 => bad.requests[0].outbound = false,
            4 => bad.requests.clear(),
            5 => bad.protected[0].command.as_mut().unwrap().recipient = key.clone(),
            6 => bad.request_receipts.push(RequestReceipt {
                event: InboundRequestEvent {
                    id: bad.protected[0].proof.id.to_hex(),
                    created_at: 1,
                },
                sender: peer.public_key().to_hex(),
            }),
            7 => bad.request_receipts.push(RequestReceipt {
                event: InboundRequestEvent {
                    id: "ab".repeat(32),
                    created_at: u64::MAX,
                },
                sender: peer.public_key().to_hex(),
            }),
            8 => bad.protected[0].notify = true,
            _ => bad.requests[0].state = PendingState::Approved,
        }
        assert!(to_snapshot(&bad, &key).is_err(), "mutation {mutation}");
        equivalent(&file, &copy(&file));
    }
}

#[tokio::test]
async fn recovered_snapshot_cannot_drop_duplicate_or_modify_fields() {
    let (_dir, local, _, file) = journal().await;
    let key = local.public_key().to_hex();
    for mutation in 0..9 {
        let mut snapshot = to_snapshot(&file, &key).unwrap();
        match mutation {
            0 => snapshot.known.clear(),
            1 => snapshot.payloads.clear(),
            2 => snapshot.known[0]["retain_until"] = json!(0),
            3 => snapshot.payloads[0]["future_bytes"] = json!(0),
            4 => snapshot.payloads[0]["generation"]["unrecognized"] = json!(true),
            5 => snapshot.metadata["row_order"] = json!([]),
            6 => snapshot.known.push(snapshot.known[0].clone()),
            7 => snapshot.metadata["future_schema"] = json!(1),
            _ => snapshot.metadata["local_pubkey"] = json!("00".repeat(32)),
        }
        assert!(
            from_snapshot(snapshot, &key).is_err(),
            "mutation {mutation}"
        );
    }
}

#[tokio::test]
async fn full_envelope_reservation_matches_prepared_actual_bytes() {
    let (_dir, local, _, file) = journal().await;
    let key = local.public_key().to_hex();
    let snapshot = to_snapshot(&file, &key).unwrap();
    let reservation = reserved_bytes(&snapshot, [255; 32], u64::MAX, u64::MAX).unwrap();
    let prepared = prepare(&file, &key, [255; 32], u64::MAX, u64::MAX, &[9; 32]).unwrap();
    let known_growth = known_reserved_bytes(&snapshot.known[0]).unwrap()
        - serde_json::to_vec(&snapshot.known[0]).unwrap().len();
    assert_eq!(
        reservation,
        prepared.stored_bytes() - 28 + FUTURE_BYTES + known_growth
    );
    assert!(prepare(&file, &key, [0; 32], 1, 0, &[9; 32]).is_err());
}

#[tokio::test]
async fn exact_payload_reservation_boundary_and_one_byte_over() {
    let (_dir, local, _, mut file) = journal().await;
    let key = local.public_key().to_hex();
    let snapshot = to_snapshot(&file, &key).unwrap();
    let used = serde_json::to_vec(&snapshot.payloads[0]).unwrap().len() + FUTURE_BYTES;
    // Adding Some("") instead of null changes encoding by -2 bytes.
    file.requests[0].message = Some(String::new());
    let base = to_snapshot(&file, &key).unwrap();
    let base = serde_json::to_vec(&base.payloads[0]).unwrap().len() + FUTURE_BYTES;
    assert_eq!(base + 2, used);
    file.requests[0].message = Some("x".repeat(storage::PAYLOAD_BYTES - 1 - base));
    assert!(to_snapshot(&file, &key).is_ok());
    file.requests[0].message.as_mut().unwrap().push('x');
    assert!(to_snapshot(&file, &key).is_err());
}

#[tokio::test]
async fn full_envelope_not_metadata_alone_controls_the_exact_boundary() {
    let (_dir, local, _, mut file) = journal().await;
    let key = local.public_key().to_hex();
    let mut row = file.requests[0].clone();
    row.id = "unowned".into();
    row.source_event_id = None;
    row.message = Some(String::new());
    file.requests.push(row);
    let snapshot = to_snapshot(&file, &key).unwrap();
    let accounting = snapshot.account().unwrap();
    let incarnation = [255_u8; 32];
    let plain = serde_json::to_vec(&json!({"format":1_u32,"incarnation":incarnation,
        "revision":u64::MAX,"watermark":u64::MAX,"snapshot":snapshot}))
    .unwrap()
    .len();
    let envelope = plain - accounting.known - accounting.payloads - accounting.unknown;
    file.requests[1].message = Some("x".repeat(storage::ENVELOPE_BYTES - envelope));
    assert!(to_snapshot(&file, &key).is_ok());
    file.requests[1].message.as_mut().unwrap().push('x');
    assert!(to_snapshot(&file, &key).is_err());
}

#[tokio::test]
async fn compact_known_record_includes_wrapper_retention_and_delimiter() {
    let (_dir, local, _, mut file) = journal().await;
    let key = local.public_key().to_hex();
    let snapshot = to_snapshot(&file, &key).unwrap();
    let used = known_reserved_bytes(&snapshot.known[0]).unwrap();
    let padding = "x".repeat(storage::COMPACT_BYTES - 1 - used);
    file.requests[0].id.push_str(&padding);
    file.protected[0].row_id = file.requests[0].id.clone();
    assert!(to_snapshot(&file, &key).is_ok());
    file.requests[0].id.push('x');
    file.protected[0].row_id = file.requests[0].id.clone();
    assert!(to_snapshot(&file, &key).is_err());
}

#[tokio::test]
async fn signed_event_bounds_are_checked_even_when_resource_pool_would_fit() {
    let (_dir, local, peer, mut file) = journal().await;
    let original_time = file.protected[0].proof.created_at;
    file.protected[0].proof = EventBuilder::new(Kind::EncryptedDirectMessage, "x".repeat(8192))
        .tag(Tag::public_key(peer.public_key()))
        .custom_created_at(original_time)
        .sign_with_keys(&local)
        .unwrap();
    file.requests[0].source_event_id = Some(file.protected[0].proof.id.to_hex());
    assert!(to_snapshot(&file, &local.public_key().to_hex()).is_err());
}

#[tokio::test]
async fn global_known_and_unknown_count_overflow_never_evicts() {
    let mut file = PendingRequestsFile::default();
    let local = "ff".repeat(32);
    for n in 0..4096 {
        file.request_receipts.push(RequestReceipt {
            event: InboundRequestEvent {
                id: format!("{n:064x}"),
                created_at: 0,
            },
            sender: format!("{n:064x}"),
        });
    }
    assert!(to_snapshot(&file, &local).is_ok());
    file.request_receipts.push(RequestReceipt {
        event: InboundRequestEvent {
            id: format!("{:064x}", 4096),
            created_at: 0,
        },
        sender: format!("{:064x}", 4096),
    });
    assert!(to_snapshot(&file, &local).is_err());
    assert_eq!(file.request_receipts.len(), 4097);
    file.request_receipts.pop();
    for n in 5000..5512 {
        file.unknown_cancels.push(UnknownCancel {
            request_id: format!("{n:064x}"),
            requester: format!("{n:064x}"),
            recipient: local.clone(),
            created_at: 0,
            decision_id: format!("{:064x}", n + 5000),
        });
    }
    assert!(to_snapshot(&file, &local).is_ok());
    file.unknown_cancels.push(UnknownCancel {
        request_id: format!("{:064x}", 5512),
        requester: format!("{:064x}", 5512),
        recipient: local.clone(),
        created_at: 0,
        decision_id: format!("{:064x}", 10512),
    });
    assert!(to_snapshot(&file, &local).is_err());
    assert_eq!(file.unknown_cancels.len(), 513);
}

#[test]
fn full_resource_array_reserves_brackets_beyond_every_rows_delimiter() {
    // Accounting-only Values, not authenticated journal or signed codec evidence.
    let base = json!({"future_bytes": FUTURE_BYTES, "padding": ""});
    let padding =
        storage::PAYLOAD_BYTES - 1 - FUTURE_BYTES - serde_json::to_vec(&base).unwrap().len();
    let row = json!({"future_bytes": FUTURE_BYTES, "padding": "x".repeat(padding)});
    let mut snapshot = storage::Snapshot {
        known: vec![],
        unknown: vec![],
        payloads: vec![row; storage::PAYLOAD_COUNT],
        metadata: json!({}),
    };
    assert!(reserved_bytes(&snapshot, [255; 32], u64::MAX, u64::MAX).is_err());
    snapshot.payloads[0]["padding"] = json!("x".repeat(padding - 1));
    assert!(reserved_bytes(&snapshot, [255; 32], u64::MAX, u64::MAX).is_ok());
}

#[tokio::test]
async fn per_remote_known_and_unknown_limits_are_independent() {
    let (_dir, local, peer, mut file) = journal().await;
    let key = local.public_key().to_hex();
    for n in 0..255 {
        file.request_receipts.push(RequestReceipt {
            event: InboundRequestEvent {
                id: format!("{n:064x}"),
                created_at: 1,
            },
            sender: peer.public_key().to_hex(),
        });
    }
    assert!(to_snapshot(&file, &key).is_ok());
    file.request_receipts.push(RequestReceipt {
        event: InboundRequestEvent {
            id: format!("{:064x}", 999),
            created_at: 1,
        },
        sender: peer.public_key().to_hex(),
    });
    assert!(to_snapshot(&file, &key).is_err());
    file.request_receipts.pop();
    for n in 1000..1016 {
        file.unknown_cancels.push(UnknownCancel {
            request_id: format!("{n:064x}"),
            requester: peer.public_key().to_hex(),
            recipient: key.clone(),
            created_at: 1,
            decision_id: format!("{:064x}", n + 1000),
        });
    }
    assert!(to_snapshot(&file, &key).is_ok());
    file.unknown_cancels.push(UnknownCancel {
        request_id: format!("{:064x}", 2000),
        requester: peer.public_key().to_hex(),
        recipient: key.clone(),
        created_at: 1,
        decision_id: format!("{:064x}", 4000),
    });
    assert!(to_snapshot(&file, &key).is_err());
}

// Review-only regression to place beside lane114 tests after existing-owner intake.
// AUTHORED, NOT COMPILED OR EXECUTED. Uses unchanged journal() test helper.
// No new mapper or production schema. Demonstrates logical reserve pool mismatch.
#[tokio::test]
async fn admitted_pending_compact_receipt_must_fit_accepting_transition() {
    let (_dir, local, _, mut file) = journal().await;
    let key = local.public_key().to_hex();
    let snapshot = to_snapshot(&file, &key).unwrap();
    let used = serde_json::to_vec(&snapshot.known[0]).unwrap().len();
    let padding = "x".repeat(storage::COMPACT_BYTES - 1 - used);
    file.requests[0].id.push_str(&padding);
    file.protected[0].row_id = file.requests[0].id.clone();
    // Same admitted boundary intentionally exercised by authored test114 #8.
    // Correction may reject here prospectively rather than reserve invalid state.
    if to_snapshot(&file, &key).is_err() {
        return;
    }
    file.protected[0].terminal = Some(Terminal::Accepting);
    file.protected[0].decision_id = Some("11".repeat(32));
    // Sent is already the correct Accepting display state, proof/command unchanged.
    let transitioned = to_snapshot(&file, &key);
    assert!(
        transitioned.is_ok(),
        "admitted future reservation failed on compact terminal receipt: {:?}",
        transitioned.err()
    );
}

#[test]
fn prospective_known_array_reserves_brackets_beyond_delimiters() {
    // Accounting-only control: no claim of authenticated journal provenance.
    let mut row = json!({"kind":"generation", "receipt":["id", "peer", true, 1,
        "row", null, null, null], "retain_until": 2592301});
    let maximum = known_reserved_bytes(&row).unwrap();
    let padding = storage::COMPACT_BYTES - 1 - maximum;
    row["receipt"][4] = json!(format!("row{}", "x".repeat(padding)));
    let mut snapshot = storage::Snapshot {
        known: vec![row; storage::KNOWN_COUNT],
        unknown: vec![],
        payloads: vec![],
        metadata: json!({}),
    };
    assert!(reserved_bytes(&snapshot, [255; 32], u64::MAX, u64::MAX).is_err());
    snapshot.known[0]["receipt"][4] = json!(format!("row{}", "x".repeat(padding - 1)));
    assert!(reserved_bytes(&snapshot, [255; 32], u64::MAX, u64::MAX).is_ok());
}

#[tokio::test]
async fn prospective_compact_boundary_fits_every_defined_terminal_representation() {
    let (_dir, local, _, mut file) = journal().await;
    let key = local.public_key().to_hex();
    let snapshot = to_snapshot(&file, &key).unwrap();
    let maximum = known_reserved_bytes(&snapshot.known[0]).unwrap();
    file.requests[0]
        .id
        .push_str(&"x".repeat(storage::COMPACT_BYTES - 1 - maximum));
    file.protected[0].row_id = file.requests[0].id.clone();
    let snapshot = to_snapshot(&file, &key).unwrap();
    assert_eq!(
        known_reserved_bytes(&snapshot.known[0]).unwrap(),
        storage::COMPACT_BYTES - 1
    );
    for terminal in [
        Terminal::Accepting,
        Terminal::Accepted,
        Terminal::Rejected,
        Terminal::Cancelled,
    ] {
        let mut projected = snapshot.known[0].clone();
        projected["receipt"][5] = serde_json::to_value(terminal).unwrap();
        projected["receipt"][6] = json!("f".repeat(64));
        assert!(serde_json::to_vec(&projected).unwrap().len() < storage::COMPACT_BYTES);
    }
    file.protected[0].terminal = Some(Terminal::Accepting);
    file.protected[0].decision_id = Some("f".repeat(64));
    assert!(to_snapshot(&file, &key).is_ok());
}

// Structural mapping coverage for the selected lane96/126 DTO. This does not
// establish paired-peer compatibility or replace the caller semantic verifier.
#[tokio::test]
async fn retry_name_provenance_survives_snapshot_roundtrip() {
    for input in [
        None,
        Some(nostr_handshake::RpcNameInput { name: None }),
        Some(nostr_handshake::RpcNameInput {
            name: Some(String::new()),
        }),
        Some(nostr_handshake::RpcNameInput {
            name: Some("explicit-name".into()),
        }),
    ] {
        let (dir, local, peer) = super::super::tests::fixture().await;
        let mut command = super::super::tests::command("mapper-retry-name", &peer);
        command.payload.name = input.as_ref().and_then(|value| value.name.clone());
        command.rpc_name = input.clone();
        prepare_outbound(dir.path(), command).await.unwrap();
        let file = load_pending_file(dir.path()).await.unwrap();
        let before = file.protected[0].command.as_ref().unwrap();
        assert_eq!(before.rpc_name, input);
        let expected = serde_json::to_value(before).unwrap();
        assert_eq!(expected.get("rpc_name").is_some(), input.is_some());
        let snapshot = to_snapshot(&file, &local.public_key().to_hex()).unwrap();
        let restored = from_snapshot(snapshot, &local.public_key().to_hex()).unwrap();
        equivalent(&file, &restored);
        let after = restored.protected[0].command.as_ref().unwrap();
        assert_eq!(after.rpc_name, input);
        assert_eq!(serde_json::to_value(after).unwrap(), expected);
    }
}
