//! SOURCE ONLY / Rust UNRUN. Child of nostr_handshake::lifecycle.
//! Real production start/admit/close/join/run_slot/cleanup_slot; no model owner.
//! Fixture substitutions are narrowly disclosed at their use sites below.
//! Native connected/stalled SDK joins and actual Server/main error continuations
//! require the additional hooks in INTERFACE-REQUIREMENTS.md; NOT proved here.

use super::*;
use std::sync::Weak;

// Loopback is used only by the isolated backend runner. Exercise the real SDK
// producer, explicit subscription, transport acknowledgement and cleanup path;
// there is deliberately no activation/identity/storage substitution in production.
#[tokio::test]
async fn connected_snapshot_releases_only_after_owner_cleanup() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite_026::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let relay = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite_026::accept_async(socket).await.unwrap();
        while let Some(message) = socket.next().await {
            let Ok(Message::Text(text)) = message else {
                continue;
            };
            let value: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
            if value[0] == "REQ" {
                socket
                    .send(Message::Text(
                        serde_json::json!(["EOSE", value[1]]).to_string().into(),
                    ))
                    .await
                    .unwrap();
                break;
            }
        }
        // Keep the producer alive until the actual owner seals and joins it.
        while let Some(message) = socket.next().await {
            if message.is_err() || matches!(message, Ok(Message::Close(_))) {
                break;
            }
        }
    });
    let gate = IdentityTransport::default();
    let transport = gate.begin().unwrap();
    let snapshot = HandshakeSnapshot::new(&[url]).unwrap();
    snapshot.freeze(&transport).unwrap();
    let client = build_handshake_snapshot_client(None, transport.clone()).unwrap();
    let notifications = client.notifications();
    for url in &snapshot.relays {
        assert!(client.add_relay(url.clone()).await.unwrap());
    }
    let mut relay_owners = HandshakeRelayOwners::default();
    relay_owners
        .prepare(&client, &snapshot.relays)
        .await
        .unwrap();
    client.connect().await;
    let output = client
        .pool()
        .subscribe_with_id_to(
            snapshot.relays.clone(),
            snapshot.subscription.clone(),
            vec![Filter::new().kind(Kind::EncryptedDirectMessage)],
            SubscribeOptions::default(),
        )
        .await
        .unwrap();
    snapshot.check_setup(&transport, &output).unwrap();
    let slot = PollSlot {
        transport,
        resources: tokio::sync::Mutex::new(PollResources {
            identity_dir: PathBuf::new(),
            relays: Vec::new(),
            proxy: None,
            since: None,
            keys: None,
            snapshot: Some(snapshot),
            client: Some(client),
            notifications: Some(notifications),
            relay_owners,
            connect_started: true,
            events: Vec::new(),
            handshakes: Vec::new(),
            collection: Ok(()),
            cleanup_done: false,
            cleanup_result: Ok(()),
            quiescence: None,
        }),
        reply: tokio::sync::Mutex::new(None),
    };
    {
        let mut resources = slot.resources.lock().await;
        assert_eq!(
            require_sdk_task_join(resources.quiescence.as_ref()),
            Err(Failure::NotQuiescent)
        );
        let PollResources {
            notifications,
            snapshot,
            events,
            ..
        } = &mut *resources;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !snapshot.as_ref().unwrap().eose.iter().all(|done| *done) {
                let message = notifications.as_mut().unwrap().recv().await.unwrap();
                snapshot
                    .as_mut()
                    .unwrap()
                    .notification(&slot.transport, message, events)
                    .unwrap();
            }
        })
        .await
        .unwrap();
    }
    assert!(matches!(gate.begin(), Err(Failure::PollAlreadyActive)));
    cleanup_slot(&slot).await.unwrap();
    cleanup_slot(&slot).await.unwrap(); // retry does not reconstruct a producer
    {
        let resources = slot.resources.lock().await;
        assert!(resources.client.is_none());
        assert!(resources.notifications.is_none());
        assert!(resources.relay_owners.relays.is_empty());
        assert_eq!(
            release_handshake_batch(
                resources.collection,
                resources.cleanup_result,
                require_sdk_task_join(resources.quiescence.as_ref()),
                vec![7]
            ),
            Ok(vec![7])
        );
        // A receipt cannot erase either collection failure or first sticky
        // transport failure. These remain separate from ownership completion.
        assert_eq!(
            release_handshake_batch(
                Err(Failure::BroadcastLag),
                resources.cleanup_result,
                require_sdk_task_join(resources.quiescence.as_ref()),
                vec![7]
            ),
            Err(Failure::BroadcastLag)
        );
    }
    assert!(matches!(gate.begin(), Err(Failure::PollAlreadyActive)));
    drop(slot);
    assert!(gate.begin().is_ok());
    tokio::time::timeout(Duration::from_secs(5), relay)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn incomplete_cleanup_cannot_issue_receipt_or_release_exclusion() {
    let _serial = SERIAL.lock().await;
    let service = HandshakeLifecycle::start();
    let receiver = admit(&service);
    let slot = service
        .owner
        .state
        .lock()
        .unwrap()
        .slot
        .as_ref()
        .unwrap()
        .clone();
    // No await has yielded to the supervisor. Hold a real worker reservation
    // through cleanup: a sealed transport with live work is not quiescent.
    let permit = slot.transport.try_application_work().unwrap();
    assert_eq!(cleanup_slot(&slot).await, Err(Failure::NotQuiescent));
    {
        let resources = slot.resources.lock().await;
        assert!(!resources.cleanup_done);
        assert_eq!(
            require_sdk_task_join(resources.quiescence.as_ref()),
            Err(Failure::NotQuiescent)
        );
    }
    excluded();
    permit.complete();
    cleanup_slot(&slot).await.unwrap();
    {
        let resources = slot.resources.lock().await;
        assert_eq!(require_sdk_task_join(resources.quiescence.as_ref()), Ok(()));
        // Finishing ownership cannot turn missing EOSE into protocol success.
        assert_eq!(
            resources.cleanup_result,
            Err(Failure::SubscriptionIncomplete)
        );
        assert_eq!(
            release_handshake_batch(
                resources.collection,
                resources.cleanup_result,
                require_sdk_task_join(resources.quiescence.as_ref()),
                vec![7]
            ),
            Err(Failure::SubscriptionIncomplete)
        );
    }
    drop(receiver);
    drop(slot);
    service.join().await.unwrap();
    assert!(HANDSHAKE_TRANSPORT.get().unwrap().begin().is_ok());
}

// Production admission deliberately shares one process-wide transport. Serialize
// this module's tests without replacing that gate with a per-test transport.
use crate::nostr_handshake::TEST_POLL_SERIAL as SERIAL;

fn relays() -> Vec<String> {
    vec!["wss://one.example".into(), "wss://two.example".into()]
}

fn admit(service: &HandshakeLifecycle) -> oneshot::Receiver<Reply> {
    // Private entry bypasses activation ONLY inside this child test module.
    // Receiver is dropped before owner collection, so no identity file is read.
    service
        .admission()
        .admit(Path::new("unused-lifecycle-fixture"), &relays(), None, None)
        .expect("synchronous service registration")
}

fn excluded() {
    assert!(matches!(
        HANDSHAKE_TRANSPORT.get().unwrap().begin(),
        Err(Failure::PollAlreadyActive)
    ));
}

fn assert_closed(service: &HandshakeLifecycle) {
    assert!(*service.subscribe_stop().borrow());
    assert!(service.owner.state.lock().unwrap().closing);
    assert!(service
        .admission()
        .admit(Path::new("unused-lifecycle-fixture"), &relays(), None, None)
        .is_err());
}

fn weak_slot(service: &HandshakeLifecycle) -> Weak<PollSlot> {
    Arc::downgrade(service.owner.state.lock().unwrap().slot.as_ref().unwrap())
}

#[tokio::test(flavor = "current_thread")]
async fn cancelled_before_first_owner_poll_remains_registered_until_join() {
    let _serial = SERIAL.lock().await;
    let service = HandshakeLifecycle::start();
    // No suspension since spawn: current-thread executor cannot poll owner yet.
    let receiver = admit(&service);
    let slot = weak_slot(&service); // observer is weak, cannot manufacture exclusion
    drop(receiver);
    assert!(service.owner.state.lock().unwrap().slot.is_some());
    assert!(slot.upgrade().is_some());
    excluded();
    service.close();
    assert_closed(&service);
    service.join().await.unwrap();
    assert!(service.supervisor.lock().await.is_none());
    assert!(service.owner.state.lock().unwrap().slot.is_none());
    assert!(slot.upgrade().is_none());
    assert!(service.owner.state.lock().unwrap().last_failure.is_some());
    assert!(HANDSHAKE_TRANSPORT.get().unwrap().begin().is_ok());
}

#[tokio::test(flavor = "current_thread")]
async fn cancelled_partial_native_setup_keeps_complete_frozen_expectations() {
    let _serial = SERIAL.lock().await;
    let service = HandshakeLifecycle::start();
    let receiver = admit(&service);
    let slot = service
        .owner
        .state
        .lock()
        .unwrap()
        .slot
        .as_ref()
        .unwrap()
        .clone();
    let weak = Arc::downgrade(&slot);
    let mut resources = slot.resources.lock().await;
    // Existing145 unconnected-client fixture operations, applied to the ACTUAL
    // admitted resources. We substitute the collector's scheduling at its first
    // add boundary, not ownership, cancellation, or cleanup. No connect occurs.
    resources.client = Some(build_handshake_snapshot_client(None, slot.transport.clone()).unwrap());
    resources.notifications = Some(resources.client.as_ref().unwrap().notifications());
    let first = resources.snapshot.as_ref().unwrap().relays[0].clone();
    assert!(resources
        .client
        .as_ref()
        .unwrap()
        .add_relay(first.clone())
        .await
        .unwrap());
    assert_eq!(
        resources
            .client
            .as_ref()
            .unwrap()
            .pool()
            .all_relays()
            .await
            .len(),
        1
    );
    let expected: Vec<_> = resources
        .snapshot
        .as_ref()
        .unwrap()
        .relays
        .iter()
        .map(|url| url.as_str().to_owned())
        .collect();
    assert_eq!(expected, relays()); // complete frozen set, not just added relay
    assert!(!resources.connect_started);
    drop(receiver);
    assert_eq!(resources.snapshot.as_ref().unwrap().relays.len(), 2);
    drop(resources);
    drop(slot); // no test-owned strong transport/client/slot at exclusion check
    excluded();
    service.close();
    service.join().await.unwrap(); // actual supervisor -> cleanup -> native joins
    assert!(weak.upgrade().is_none()); // all service resources truly released
    assert!(service.supervisor.lock().await.is_none());
    assert!(service.owner.state.lock().unwrap().last_failure.is_some());
    assert!(HANDSHAKE_TRANSPORT.get().unwrap().begin().is_ok());
}

#[tokio::test(flavor = "current_thread")]
async fn admission_and_close_are_serialized_for_shared_manual_background_capabilities() {
    let _serial = SERIAL.lock().await;
    let service = HandshakeLifecycle::start();
    let manual = service.admission();
    let background = service.admission();
    assert!(Arc::ptr_eq(
        manual.owner.as_ref().unwrap(),
        background.owner.as_ref().unwrap()
    ));
    // Admission wins the exact lock. Labels identify two capability consumers;
    // this is NOT a full RPC dispatch/background timer integration test.
    let receiver = manual
        .admit(Path::new("unused-lifecycle-fixture"), &relays(), None, None)
        .unwrap();
    service.close();
    assert_closed(&service);
    assert!(background
        .admit(Path::new("unused-lifecycle-fixture"), &relays(), None, None)
        .is_err());
    excluded();
    drop(receiver);
    service.join().await.unwrap();
    assert!(service.owner.state.lock().unwrap().slot.is_none());

    let service = HandshakeLifecycle::start();
    let manual = service.admission();
    let background = service.admission();
    service.close(); // Close wins: neither capability may create a lifetime.
    assert!(manual
        .admit(Path::new("unused-lifecycle-fixture"), &relays(), None, None)
        .is_err());
    assert!(background
        .admit(Path::new("unused-lifecycle-fixture"), &relays(), None, None)
        .is_err());
    assert!(service.owner.state.lock().unwrap().slot.is_none());
    service.join().await.unwrap();
    assert!(service.supervisor.lock().await.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn pending_cleanup_blocks_real_service_join_and_retry_retains_handle() {
    let _serial = SERIAL.lock().await;
    let service = HandshakeLifecycle::start();
    let receiver = admit(&service);
    let slot = service
        .owner
        .state
        .lock()
        .unwrap()
        .slot
        .as_ref()
        .unwrap()
        .clone();
    let weak = Arc::downgrade(&slot);
    // Scheduling-only substitute: hold actual resource mutex, making run_slot
    // pending. This is NOT evidence of a stalled native producer JoinHandle.
    let guard = slot.resources.lock().await;
    drop(receiver);
    let mut join = Box::pin(service.join());
    assert!(join.as_mut().now_or_never().is_none());
    assert_closed(&service);
    // The pinned waiter owns the supervisor mutex. Cancelling this waiter must
    // not detach/take its JoinHandle; production join() promises retryability.
    drop(join);
    assert!(service.supervisor.lock().await.as_ref().is_some());
    drop(guard);
    drop(slot);
    // No extra strong reference now: exclusion is held by real service storage.
    excluded();
    assert!(service.owner.state.lock().unwrap().slot.is_some());
    service.join().await.unwrap(); // positive control: same owner can complete
    assert!(service.supervisor.lock().await.is_none());
    assert!(weak.upgrade().is_none());
    assert!(HANDSHAKE_TRANSPORT.get().unwrap().begin().is_ok());
}

#[tokio::test(flavor = "current_thread")]
async fn public_poll_still_refuses_activation_without_registering_resources() {
    let _serial = SERIAL.lock().await;
    let service = HandshakeLifecycle::start();
    let error = service
        .admission()
        .poll(Path::new("unused-lifecycle-fixture"), &relays(), None, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("C01_POLICY_PENDING"));
    assert!(service.owner.state.lock().unwrap().slot.is_none());
    assert_eq!(require_sdk_task_join(None), Err(Failure::NotQuiescent));
    service.join().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn supervisor_join_error_recovery_survives_repeated_cancelled_waiters() {
    let _serial = SERIAL.lock().await;
    let service = HandshakeLifecycle::start();
    let receiver = admit(&service);
    let slot = service
        .owner
        .state
        .lock()
        .unwrap()
        .slot
        .as_ref()
        .unwrap()
        .clone();
    let weak = Arc::downgrade(&slot);
    let guard = slot.resources.lock().await;
    drop(receiver);
    // Test-only fault: stop the original supervisor before it can collect.
    // Await completion readiness without consuming its handle: production join
    // must observe the actual JoinError and install its recovery continuation.
    {
        let handle = service.supervisor.lock().await;
        let task = handle.as_ref().unwrap();
        task.abort();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("injected supervisor cancellation must settle");
    }
    for _ in 0..3 {
        let mut waiter = Box::pin(service.join());
        assert!(waiter.as_mut().now_or_never().is_none());
        drop(waiter);
        // Pre-fix fails here: the JoinError branch has cleared the only handle.
        assert!(service.supervisor.lock().await.is_some());
        assert_closed(&service);
        let state = service.owner.state.lock().unwrap();
        assert!(state.unresolved);
        assert!(state
            .last_failure
            .as_ref()
            .unwrap()
            .starts_with("supervisor join:"));
        assert!(Arc::ptr_eq(state.slot.as_ref().unwrap(), &slot));
        drop(state);
        assert!(!guard.cleanup_done);
        excluded();
        tokio::task::yield_now().await;
    }
    drop(guard);
    // No join waiter exists here. The retained service driver must make real
    // cleanup progress on its own. Mutex scheduling, NOT a native SDK stall.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if slot.resources.lock().await.cleanup_done {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("service-owned recovery must progress without a waiter");
    drop(slot);
    excluded(); // only production storage/driver now owns the slot
    assert!(weak.upgrade().is_some());
    let mut rejoined = Box::pin(service.join());
    assert!(rejoined.as_mut().now_or_never().is_none());
    drop(rejoined);
    assert!(service.owner.state.lock().unwrap().unresolved);
    assert_closed(&service);
    assert_eq!(require_sdk_task_join(None), Err(Failure::NotQuiescent));
    // Test-only teardown of intentional forever-STOPPING state. Abort is NOT a
    // production join receipt or successful stop; reap before dropping fixture.
    let recovery = service.supervisor.lock().await.take().unwrap();
    recovery.abort();
    assert!(recovery.await.unwrap_err().is_cancelled());
    drop(service);
    assert!(weak.upgrade().is_none());
    assert!(HANDSHAKE_TRANSPORT.get().unwrap().begin().is_ok());
}
