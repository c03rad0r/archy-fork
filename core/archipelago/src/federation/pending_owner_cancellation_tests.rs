use super::*;
use nostr_sdk::prelude::*;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

#[tokio::test]
async fn cancelled_started_final_effect_retains_pending_ownership_until_completion() {
    let (dir, _, peer) = super::super::tests::fixture().await;
    let (_, event) = prepare_outbound(
        dir.path(),
        super::super::tests::command("cancel-started", &peer),
    )
    .await
    .unwrap();
    let path = dir.path().to_owned();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, wait) = mpsc::sync_channel(1);
    let effects = Arc::new(AtomicUsize::new(0));
    let count = effects.clone();
    let task = tokio::spawn(async move {
        at_final_publication(&path, event.id.to_hex(), event.id.to_hex(), move || {
            let _ = entered.send(());
            wait.recv()?;
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
    });
    started.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(PENDING_STORE_LOCK.try_lock().is_err());
    release.send(()).unwrap();
    let guard = PENDING_STORE_LOCK.lock().await;
    assert_eq!(effects.load(Ordering::SeqCst), 1);
    drop(guard);
}

struct ObservedHold {
    pending: Option<SharedPendingGuard>,
    decision: Option<SharedDecisionGuard>,
    dropped: Option<tokio::sync::oneshot::Sender<()>>,
}
impl Drop for ObservedHold {
    fn drop(&mut self) {
        self.pending.take();
        self.decision.take();
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(());
        }
    }
}

#[tokio::test]
async fn cancelled_queued_job_is_revoked_and_releases_both_guards_only_when_dequeued() {
    let (dir, _, _) = super::super::tests::fixture().await;
    let path = dir.path().to_owned();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, wait) = mpsc::sync_channel(1);
    let blocker = tokio::spawn(async move {
        call(&path, move |_| {
            let _ = entered.send(());
            wait.recv()?;
            Ok(())
        })
        .await
    });
    started.await.unwrap();
    let decision = Arc::new(outbound_decision_guard().await);
    let pending = Arc::new(PENDING_STORE_LOCK.lock().await);
    let (dropped, released) = tokio::sync::oneshot::channel();
    let effects = Arc::new(AtomicUsize::new(0));
    let count = effects.clone();
    let hold = ObservedHold {
        pending: Some(pending.clone()),
        decision: Some(decision.clone()),
        dropped: Some(dropped),
    };
    let mut queued = Box::pin(call_held(dir.path(), hold, move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));
    std::future::poll_fn(|cx| {
        assert!(queued.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(queued);
    drop(pending);
    drop(decision);
    assert!(PENDING_STORE_LOCK.try_lock().is_err());
    assert!(OUTBOUND_DECISION_LOCK.try_lock().is_err());
    release.send(()).unwrap();
    blocker.await.unwrap().unwrap();
    released.await.unwrap();
    assert_eq!(effects.load(Ordering::SeqCst), 0);
    drop(outbound_decision_guard().await);
    drop(PENDING_STORE_LOCK.lock().await);
}

#[tokio::test]
async fn readiness_is_bound_to_identity_path_and_live_service_not_retained_expiry() {
    let (dir, local, peer) = super::super::tests::fixture().await;
    let payload = super::super::tests::command("expired-history", &local).payload;
    let content = nip44::encrypt(
        peer.secret_key(),
        &local.public_key(),
        serde_json::to_string(&HandshakeMessage::CorrelatedRequest {
            request: payload.clone(),
            command: None,
        })
        .unwrap(),
        nip44::Version::V2,
    )
    .unwrap();
    let proof = EventBuilder::new(Kind::EncryptedDirectMessage, content)
        .tag(Tag::public_key(local.public_key()))
        .custom_created_at(Timestamp::from(1))
        .sign_with_keys(&peer)
        .unwrap();
    let mut file = PendingRequestsFile::default();
    file.requests.push(PendingPeerRequest {
        id: "expired-history".into(),
        from_nostr_pubkey: peer.public_key().to_hex(),
        from_nostr_npub: peer.public_key().to_bech32().unwrap(),
        from_did: payload.from_did,
        from_name: payload.name,
        message: payload.message,
        received_at: "1970-01-01T00:00:01+00:00".into(),
        state: PendingState::Expired,
        outbound: false,
        source_event_id: Some(proof.id.to_hex()),
    });
    file.protected.push(generation(
        proof.clone(),
        "expired-history".into(),
        false,
        None,
    ));
    fixture::seed(dir.path(), &file).await.unwrap();
    fixture::restart(dir.path()).await.unwrap();
    require_ready(dir.path(), &local.public_key().to_hex())
        .await
        .unwrap();
    assert!(require_action_time(&proof).is_err());
    assert!(require_ready(dir.path(), &peer.public_key().to_hex())
        .await
        .is_err());
    let foreign = tempfile::tempdir().unwrap();
    assert!(require_ready(foreign.path(), &local.public_key().to_hex())
        .await
        .is_err());
    fixture::kill_service(dir.path());
    assert!(require_ready(dir.path(), &local.public_key().to_hex())
        .await
        .is_err());
    assert!(require_ready(dir.path(), &local.public_key().to_hex())
        .await
        .is_err());
}
