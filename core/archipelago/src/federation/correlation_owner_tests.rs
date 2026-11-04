use super::*;
use nostr_sdk::prelude::*;

#[test]
fn automatic_batches_use_persisted_global_pacing_and_oldest_due_fairness() {
    let local = Keys::generate();
    let peer = Keys::generate();
    let mut file = PendingRequestsFile::default();
    for index in 0..8 {
        let proof = nostr_handshake::prepare_with_keys(
            &peer,
            &local.public_key(),
            &HandshakeMessage::CorrelatedRequest {
                request: RequestPayload {
                    from_did: format!("did:key:fixture{index}"),
                    name: None,
                    message: None,
                    version: "fixture".into(),
                },
                command: None,
            },
        )
        .unwrap();
        let mut record = generation(proof.clone(), index.to_string(), false, None);
        record.outbox = Some(proof); // scheduling only; not a publication authorization
        record.notify = true;
        file.protected.push(record);
    }
    let now = file
        .protected
        .iter()
        .map(|r| r.proof.created_at.as_u64())
        .max()
        .unwrap() as i64;
    let first = due_replies(&file, now).unwrap();
    assert_eq!(first.len(), 4);
    for &index in &first {
        file.protected[index].attempts = 1;
        file.protected[index].next_attempt = now + 60;
    }
    file.retry_batch_not_before = now + 30;
    // Roundtrip proves pacing is not a process-local timer.
    let restored: PendingRequestsFile =
        serde_json::from_slice(&serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(due_replies(&restored, now + 29).unwrap().is_empty());
    let second = due_replies(&restored, now + 30).unwrap();
    assert_eq!(second.len(), 4);
    assert!(second.iter().all(|index| !first.contains(index)));
    assert!(due_replies(&restored, now + REQUEST_HORIZON as i64 + 1)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn actual_claim_persists_batch_floor_and_restart_does_not_claim_remaining_due_reply() {
    let (dir, local, peer) = super::tests::fixture().await;
    for _ in 0..5 {
        let proof = nostr_handshake::prepare_with_keys(
            &peer,
            &local.public_key(),
            &HandshakeMessage::CorrelatedRequest {
                request: super::tests::command("batch", &local).payload,
                command: None,
            },
        )
        .unwrap();
        let row = receive_request(dir.path(), &proof).await.unwrap().unwrap();
        local_decision(dir.path(), &row.id, PeerDecision::Reject { reason: None })
            .await
            .unwrap();
    }
    let before = i64::try_from(validated_time().unwrap()).unwrap();
    assert_eq!(claim_replies(dir.path()).await.unwrap().len(), 4);
    let after = i64::try_from(validated_time().unwrap()).unwrap();
    let mut file = load_pending_file(dir.path()).await.unwrap();
    assert!(
        file.retry_batch_not_before >= before + 30 && file.retry_batch_not_before <= after + 30
    );
    assert_eq!(
        file.protected
            .iter()
            .filter(|r| r.attempts == 0 && r.next_attempt == 0)
            .count(),
        1
    );
    // Keep restart timing independent of host scheduling. This is explicit
    // conservative due-floor fixture data, never a substituted clock authority.
    file.retry_batch_not_before = after + 3600;
    protected_owner::fixture::seed(dir.path(), &file)
        .await
        .unwrap();
    protected_owner::fixture::restart(dir.path()).await.unwrap();
    assert!(claim_replies(dir.path()).await.unwrap().is_empty());
    assert_eq!(
        load_pending_file(dir.path())
            .await
            .unwrap()
            .retry_batch_not_before,
        file.retry_batch_not_before
    );
}

#[tokio::test]
async fn legacy_plaintext_correlation_is_refused_without_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("federation"))
        .await
        .unwrap();
    let path = dir.path().join(PENDING_FILE);
    let bytes = br#"{"requests":[],"unknown_cancels":[{"request_id":"legacy","requester":"a","recipient":"b","created_at":1,"decision_id":"c"}]}"#;
    fs::write(&path, bytes).await.unwrap();
    assert!(load_pending_file(dir.path())
        .await
        .unwrap_err()
        .to_string()
        .contains("C01_MIGRATION_REQUIRED"));
    assert_eq!(fs::read(path).await.unwrap().as_slice(), &bytes[..]);
}
