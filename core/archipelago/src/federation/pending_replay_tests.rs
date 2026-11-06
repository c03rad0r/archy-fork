use super::*;

// Regression source only in the restoration packet: native execution requires
// fresh admission and scripts/test-backend-isolated.sh.
#[tokio::test]
async fn legacy_suppressed_event_survives_delete_and_disk_reload() {
    let dir = tempfile::tempdir().unwrap();
    let incoming = event(90001, 60);
    let legacy = insert_inbound(
        dir.path(),
        "sender".into(),
        "npub-fixture".into(),
        "did:key:fixture".into(),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(legacy.source_event_id.is_none());
    assert!(receive(dir.path(), incoming.clone())
        .await
        .unwrap()
        .is_none());
    let stored = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(stored.requests.len(), 1);
    assert_eq!(stored.request_receipts.len(), 1);
    assert_eq!(stored.request_receipts[0].event.id, incoming.id);
    assert_eq!(
        stored.request_receipts[0].event.created_at,
        incoming.created_at
    );
    assert_eq!(stored.request_receipts[0].sender, "sender");
    assert_eq!(stored.requests[0].state, PendingState::Pending);
    // Exercise the same storage deletion used by PeerCancel, not a fake store.
    delete(dir.path(), &legacy.id).await.unwrap();
    drop(stored);
    let reopened = load_pending_file(dir.path()).await.unwrap();
    assert!(reopened.requests.is_empty());
    assert_eq!(reopened.request_receipts.len(), 1);
    assert!(receive(dir.path(), incoming.clone())
        .await
        .unwrap()
        .is_none());
    // A genuinely different event at the same signed second remains admissible.
    assert!(receive(
        dir.path(),
        InboundRequestEvent {
            id: format!("{:064x}", 90002),
            ..incoming
        }
    )
    .await
    .unwrap()
    .is_some());
}

#[tokio::test]
async fn legacy_suppression_obeys_both_receipt_limits_without_modifying_disk() {
    for global_limit in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        insert_inbound(
            dir.path(),
            "sender".into(),
            "npub-fixture".into(),
            "did:key:fixture".into(),
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let mut file = load_pending_file(dir.path()).await.unwrap();
        let limit = if global_limit {
            MAX_REQUEST_RECEIPTS
        } else {
            MAX_REQUEST_RECEIPTS_PER_SENDER
        };
        file.request_receipts = (0..limit)
            .map(|i| RequestReceipt {
                event: event(i as u64, 60),
                sender: if global_limit {
                    format!("other-{i}")
                } else {
                    "sender".into()
                },
            })
            .collect();
        save_pending_file(dir.path(), &file).await.unwrap();
        let before = fs::read(dir.path().join(PENDING_FILE)).await.unwrap();
        let error = receive(dir.path(), event(90001, 60)).await.unwrap_err();
        assert!(error.to_string().contains("replay receipt capacity"));
        assert_eq!(
            fs::read(dir.path().join(PENDING_FILE)).await.unwrap(),
            before
        );
        // Known duplicates must still suppress at capacity, without appending.
        assert!(receive(dir.path(), file.request_receipts[0].event.clone())
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            fs::read(dir.path().join(PENDING_FILE)).await.unwrap(),
            before
        );
    }
}

#[tokio::test]
async fn invalid_legacy_pending_timestamp_cannot_write_a_suppression_receipt() {
    let dir = tempfile::tempdir().unwrap();
    insert_inbound(
        dir.path(),
        "sender".into(),
        "npub-fixture".into(),
        "did:key:fixture".into(),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let mut file = load_pending_file(dir.path()).await.unwrap();
    file.requests[0].received_at = "invalid-timestamp".into();
    save_pending_file(dir.path(), &file).await.unwrap();
    let before = fs::read(dir.path().join(PENDING_FILE)).await.unwrap();
    assert!(receive(dir.path(), event(90001, 60)).await.is_err());
    assert_eq!(
        fs::read(dir.path().join(PENDING_FILE)).await.unwrap(),
        before
    );
    assert!(load_pending_file(dir.path())
        .await
        .unwrap()
        .request_receipts
        .is_empty());
}

fn event(number: u64, age: i64) -> InboundRequestEvent {
    InboundRequestEvent {
        id: format!("{number:064x}"),
        created_at: (chrono::Utc::now().timestamp() - age) as u64,
    }
}

async fn receive(dir: &Path, event: InboundRequestEvent) -> Result<Option<PendingPeerRequest>> {
    insert_inbound_event(
        dir,
        "sender".into(),
        "npub-fixture".into(),
        "did:key:fixture".into(),
        Some("Fixture".into()),
        None,
        event,
    )
    .await
}

#[tokio::test]
async fn rejected_event_does_not_return_but_distinct_same_second_request_can() {
    let dir = tempfile::tempdir().unwrap();
    let first = event(1, 0);
    let row = receive(dir.path(), first.clone()).await.unwrap().unwrap();
    decide(dir.path(), &row.id, PendingState::Rejected)
        .await
        .unwrap();
    // Every receive rereads durable state, with no in-memory seen-event set.
    assert!(receive(dir.path(), first.clone()).await.unwrap().is_none());
    let new = InboundRequestEvent {
        id: format!("{:064x}", 2),
        ..first
    };
    assert!(receive(dir.path(), new).await.unwrap().is_some());
    let rows = load_pending(dir.path()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].state, PendingState::Rejected);
    assert_eq!(rows[1].state, PendingState::Pending);
}

#[tokio::test]
async fn requests_coalesced_while_pending_do_not_return_after_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let row = receive(dir.path(), event(1, 1)).await.unwrap().unwrap();
    assert!(receive(dir.path(), event(2, 0)).await.unwrap().is_none());
    decide(dir.path(), &row.id, PendingState::Rejected)
        .await
        .unwrap();
    for id in [1, 2] {
        assert!(receive(dir.path(), event(id, 0)).await.unwrap().is_none());
    }
    assert_eq!(load_pending(dir.path()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn deletion_and_unrelated_store_writes_preserve_replay_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let row = receive(dir.path(), event(1, 0)).await.unwrap().unwrap();
    delete(dir.path(), &row.id).await.unwrap();
    let outbound = insert_outbound(
        dir.path(),
        "other".into(),
        "npub-other".into(),
        "did:key:other".into(),
        None,
        None,
    )
    .await
    .unwrap();
    cancel_outbound(dir.path(), &outbound.id).await.unwrap();
    assert!(receive(dir.path(), event(1, 0)).await.unwrap().is_none());
    assert!(load_pending(dir.path()).await.unwrap().is_empty());
    assert!(receive(dir.path(), event(2, 0)).await.unwrap().is_some());
}

#[tokio::test]
async fn concurrent_delivery_of_one_event_creates_one_row_and_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let incoming = event(1, 0);
    let (a, b) = tokio::join!(
        receive(dir.path(), incoming.clone()),
        receive(dir.path(), incoming)
    );
    assert_eq!(
        usize::from(a.unwrap().is_some()) + usize::from(b.unwrap().is_some()),
        1
    );
    let stored = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(stored.requests.len(), 1);
    assert_eq!(stored.request_receipts.len(), 1);
}

#[tokio::test]
async fn old_relay_events_never_get_a_fresh_lifetime_and_old_receipts_are_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let stale = event(1, (PENDING_EXPIRY_DAYS + 1) * 86400);
    let mut file = PendingRequestsFile::default();
    file.request_receipts.push(RequestReceipt {
        event: stale.clone(),
        sender: "sender".into(),
    });
    save_pending_file(dir.path(), &file).await.unwrap();
    assert!(receive(dir.path(), stale).await.unwrap().is_none());
    assert!(receive(dir.path(), event(2, -3600))
        .await
        .unwrap()
        .is_none());
    assert!(receive(dir.path(), event(3, 0)).await.unwrap().is_some());
    let stored = load_pending_file(dir.path()).await.unwrap();
    assert_eq!(stored.request_receipts.len(), 1);
    assert_eq!(stored.request_receipts[0].event.id, event(3, 0).id);
}

#[tokio::test]
async fn legacy_rejected_rows_suppress_prior_messages_without_blocking_later_requests() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = insert_inbound(
        dir.path(),
        "sender".into(),
        "npub-fixture".into(),
        "did:key:fixture".into(),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    row.state = PendingState::Rejected;
    row.received_at = (chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339();
    save_pending(dir.path(), &[row]).await.unwrap();
    assert!(receive(dir.path(), event(1, 20)).await.unwrap().is_none());
    assert!(receive(dir.path(), event(2, 0)).await.unwrap().is_some());
}

#[tokio::test]
async fn saturation_is_fail_closed_without_forgetting_existing_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = PendingRequestsFile::default();
    file.request_receipts = (0..MAX_REQUEST_RECEIPTS_PER_SENDER)
        .map(|i| RequestReceipt {
            event: event(i as u64, 0),
            sender: "sender".into(),
        })
        .collect();
    save_pending_file(dir.path(), &file).await.unwrap();
    let before = fs::read(dir.path().join(PENDING_FILE)).await.unwrap();
    assert!(receive(dir.path(), event(1000, 0)).await.is_err());
    assert!(receive(dir.path(), event(1, 0)).await.unwrap().is_none());
    assert_eq!(
        fs::read(dir.path().join(PENDING_FILE)).await.unwrap(),
        before
    );
}

#[tokio::test]
async fn global_receipt_limit_does_not_evict_live_replay_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = PendingRequestsFile::default();
    file.request_receipts = (0..MAX_REQUEST_RECEIPTS)
        .map(|i| RequestReceipt {
            event: event(i as u64, 0),
            sender: format!("sender-{i}"),
        })
        .collect();
    save_pending_file(dir.path(), &file).await.unwrap();
    assert!(receive(dir.path(), event(99999, 0)).await.is_err());
    assert_eq!(
        load_pending_file(dir.path())
            .await
            .unwrap()
            .request_receipts
            .len(),
        MAX_REQUEST_RECEIPTS
    );
}

#[tokio::test]
async fn invalid_legacy_timestamp_preserves_decision_instead_of_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = insert_inbound(
        dir.path(),
        "sender".into(),
        "npub-fixture".into(),
        "did:key:fixture".into(),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    row.state = PendingState::Rejected;
    row.received_at = "invalid-timestamp".into();
    save_pending(dir.path(), &[row]).await.unwrap();
    let before = fs::read(dir.path().join(PENDING_FILE)).await.unwrap();
    assert!(receive(dir.path(), event(1, 0)).await.is_err());
    assert_eq!(
        fs::read(dir.path().join(PENDING_FILE)).await.unwrap(),
        before
    );
}

#[tokio::test]
async fn stale_poll_still_persists_expiry_without_creating_another_request() {
    let dir = tempfile::tempdir().unwrap();
    let row = receive(dir.path(), event(1, 0)).await.unwrap().unwrap();
    let mut file = load_pending_file(dir.path()).await.unwrap();
    file.requests[0].received_at = (chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339();
    save_pending_file(dir.path(), &file).await.unwrap();
    assert!(receive(dir.path(), event(2, 31 * 86400))
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        find_by_id(dir.path(), &row.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        PendingState::Expired
    );
}

#[tokio::test]
async fn malformed_event_cannot_change_existing_decisions() {
    let dir = tempfile::tempdir().unwrap();
    let row = receive(dir.path(), event(1, 0)).await.unwrap().unwrap();
    decide(dir.path(), &row.id, PendingState::Rejected)
        .await
        .unwrap();
    let before = fs::read(dir.path().join(PENDING_FILE)).await.unwrap();
    let malformed = InboundRequestEvent {
        id: "not-an-event-id".into(),
        ..event(2, 0)
    };
    assert!(receive(dir.path(), malformed).await.is_err());
    assert_eq!(
        fs::read(dir.path().join(PENDING_FILE)).await.unwrap(),
        before
    );
}
