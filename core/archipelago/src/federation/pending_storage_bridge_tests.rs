//! Authored only. Execute through the separately admitted isolated backend owner.
use super::*;
use std::time::Duration;

struct RefusingClock;
impl QualifiedClock for RefusingClock {
    fn recover(&mut self, _: Watermark) -> std::result::Result<ClockSample, Fault> {
        Err(Fault::ClockUnavailable)
    }
    fn sample(&mut self) -> std::result::Result<ClockSample, Fault> {
        panic!("unqualified sample")
    }
}
struct UnusedFence;
impl storage::Fence for UnusedFence {
    fn load(&mut self) -> Result<Option<storage::Anchor>> {
        panic!("missing authority must refuse first")
    }
    fn preflight(&mut self, _: &storage::Anchor) -> Result<()> {
        panic!("unexpected preflight")
    }
    fn compare_and_advance(
        &mut self,
        _: Option<&storage::Anchor>,
        _: &storage::Anchor,
    ) -> Result<()> {
        panic!("unexpected write")
    }
}
fn never_authenticate(_: &PendingRequestsFile, _: &storage::Anchor) -> Result<()> {
    panic!("unexpected authentication")
}
#[test]
fn absent_clock_refuses_before_fence_or_path() {
    let result = PendingStorageBridge::<RefusingClock, UnusedFence>::recover(
        Path::new("unused-missing-clock"),
        [0; 32],
        "unused".into(),
        None,
        Some(UnusedFence),
        never_authenticate,
    );
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("qualified clock unavailable"));
}
#[test]
fn absent_fence_refuses_before_path() {
    let result = PendingStorageBridge::<RefusingClock, UnusedFence>::recover(
        Path::new("unused-missing-fence"),
        [0; 32],
        "unused".into(),
        Some(RefusingClock),
        None,
        never_authenticate,
    );
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("independent fence unavailable"));
}
#[test]
fn receipt_retention_refuses_deletion_and_rewrite() {
    let mut old = PendingRequestsFile::default();
    old.request_receipts.push(RequestReceipt {
        event: InboundRequestEvent {
            id: "a".repeat(64),
            created_at: 1,
        },
        sender: "b".repeat(64),
    });
    assert!(preserve_retained(&old, &PendingRequestsFile::default()).is_err());
    let mut next: PendingRequestsFile =
        serde_json::from_value(serde_json::to_value(&old).unwrap()).unwrap();
    assert!(preserve_retained(&old, &next).is_ok());
    next.request_receipts[0].event.created_at = 2;
    assert!(preserve_retained(&old, &next).is_err());
    old.request_receipts.clear();
    old.unknown_cancels.push(UnknownCancel {
        request_id: "a".repeat(64),
        requester: "b".repeat(64),
        recipient: "c".repeat(64),
        created_at: 1,
        decision_id: "d".repeat(64),
    });
    assert!(preserve_retained(&old, &PendingRequestsFile::default()).is_err());
    let next = serde_json::from_value(serde_json::to_value(&old).unwrap()).unwrap();
    assert!(preserve_retained(&old, &next).is_ok());
}

#[test]
fn automatic_batch_floor_cannot_be_cleared_by_a_later_candidate() {
    let mut old = PendingRequestsFile::default();
    old.retry_batch_not_before = 100;
    let mut next = old.clone();
    assert!(preserve_retained(&old, &next).is_ok());
    next.retry_batch_not_before = 101;
    assert!(preserve_retained(&old, &next).is_ok());
    next.retry_batch_not_before = 0;
    assert!(preserve_retained(&old, &next).is_err());
}

#[test]
fn anchor_absence_and_unqualified_clock_refuse_before_storage() {
    struct ReadOnlyFixture(Option<storage::Anchor>);
    impl storage::Fence for ReadOnlyFixture {
        fn load(&mut self) -> Result<Option<storage::Anchor>> {
            Ok(self.0.clone())
        }
        fn preflight(&mut self, _: &storage::Anchor) -> Result<()> {
            panic!("unexpected write")
        }
        fn compare_and_advance(
            &mut self,
            _: Option<&storage::Anchor>,
            _: &storage::Anchor,
        ) -> Result<()> {
            panic!("unexpected write")
        }
    }
    let attempt = |anchor| {
        PendingStorageBridge::recover(
            Path::new("never-open-this-path"),
            [0; 32],
            "unused".into(),
            Some(RefusingClock),
            Some(ReadOnlyFixture(anchor)),
            never_authenticate,
        )
    };
    assert!(attempt(None)
        .err()
        .unwrap()
        .to_string()
        .contains("independent anchor absent"));
    let anchor = storage::Anchor {
        incarnation: [1; 32],
        revision: 1,
        watermark: 50,
        digest: [2; 32],
    };
    assert!(attempt(Some(anchor))
        .err()
        .unwrap()
        .to_string()
        .contains("clock recovery"));
}

#[test]
fn recovered_clock_cannot_recover_twice_or_reset_domain() {
    let sample = ClockSample {
        wall: Duration::from_secs(50),
        monotonic: Duration::from_secs(20),
        domain: [7; 16],
    };
    let mut clock = RecoveredClock {
        clock: RefusingClock,
        initial: Some(sample),
    };
    let recovered = clock.recover(Watermark::from_seconds(50)).unwrap();
    assert_eq!(recovered.domain, sample.domain);
    assert_eq!(recovered.monotonic, sample.monotonic);
    assert_eq!(recovered.wall, sample.wall);
    assert!(matches!(
        clock.recover(Watermark::from_seconds(0)),
        Err(Fault::Frozen)
    ));
}
#[test]
fn recovered_clock_refuses_higher_recovery_floor_without_clamping() {
    let mut clock = RecoveredClock {
        clock: RefusingClock,
        initial: Some(ClockSample {
            wall: Duration::from_secs(50),
            monotonic: Duration::from_secs(20),
            domain: [7; 16],
        }),
    };
    assert!(matches!(
        clock.recover(Watermark::from_seconds(51)),
        Err(Fault::RecoveryBelowWatermark)
    ));
    assert!(matches!(
        clock.recover(Watermark::from_seconds(0)),
        Err(Fault::Frozen)
    ));
}

#[test]
fn protected_commit_final_effect_expiry_and_recovery_are_bound_to_original_generation() {
    use anyhow::Result;
    use nostr_sdk::prelude::*;
    use std::cell::Cell;
    // Explicit unit fixtures, never registered as production authority.
    struct FixtureClock {
        time: Rc<Cell<u64>>,
        origin: u64,
    }
    impl QualifiedClock for FixtureClock {
        fn recover(&mut self, _: Watermark) -> std::result::Result<ClockSample, Fault> {
            self.sample()
        }
        fn sample(&mut self) -> std::result::Result<ClockSample, Fault> {
            Ok(ClockSample {
                wall: Duration::from_secs(self.time.get()),
                monotonic: Duration::from_secs(self.time.get() - self.origin),
                domain: [4; 16],
            })
        }
    }
    #[derive(Clone)]
    struct FixtureFence(Rc<RefCell<Option<storage::Anchor>>>);
    impl storage::Fence for FixtureFence {
        fn load(&mut self) -> Result<Option<storage::Anchor>> {
            Ok(self.0.borrow().clone())
        }
        fn preflight(&mut self, _: &storage::Anchor) -> Result<()> {
            Ok(())
        }
        fn compare_and_advance(
            &mut self,
            expected: Option<&storage::Anchor>,
            next: &storage::Anchor,
        ) -> Result<()> {
            anyhow::ensure!(self.0.borrow().as_ref() == expected, "fixture stale writer");
            *self.0.borrow_mut() = Some(next.clone());
            Ok(())
        }
    }
    let local = Keys::generate();
    let peer = Keys::generate();
    let payload = RequestPayload {
        from_did: "did:key:fixture".into(),
        name: None,
        message: None,
        version: "fixture".into(),
    };
    let proof = nostr_handshake::prepare_with_keys(
        &peer,
        &local.public_key(),
        &HandshakeMessage::CorrelatedRequest {
            request: payload.clone(),
            command: None,
        },
    )
    .unwrap();
    let origin = proof.created_at.as_u64();
    let row = PendingPeerRequest {
        id: "fixture-row".into(),
        from_nostr_pubkey: peer.public_key().to_hex(),
        from_nostr_npub: peer.public_key().to_bech32().unwrap(),
        from_did: payload.from_did,
        from_name: None,
        message: None,
        received_at: "fixture-display-only".into(),
        state: PendingState::Pending,
        outbound: false,
        source_event_id: Some(proof.id.to_hex()),
    };
    let dir = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = [8; 32];
    let public = local.public_key().to_hex();
    let file = PendingRequestsFile::default();
    let mut fence = FixtureFence(Rc::new(RefCell::new(None)));
    let prepared = snapshot_mapping::prepare(&file, &public, [3; 32], 1, origin, &key).unwrap();
    let store = storage::ProtectedStore::provision(dir.path(), key, prepared, &mut fence).unwrap();
    let time = Rc::new(Cell::new(origin));
    let journal = Rc::new(RefCell::new(Journal {
        store,
        fence: fence.clone(),
        file,
        local_pubkey: public.clone(),
        frozen: false,
    }));
    let initial = ClockSample {
        wall: Duration::from_secs(origin),
        monotonic: Duration::ZERO,
        domain: [4; 16],
    };
    let clock = ClockFence::recover(
        RecoveredClock {
            clock: FixtureClock {
                time: time.clone(),
                origin,
            },
            initial: Some(initial),
        },
        JournalFence(journal.clone()),
    )
    .unwrap();
    let mut bridge = PendingStorageBridge {
        clock_retired: None,
        clock,
        journal,
        _guard: None,
        fresh_acceptances: Default::default(),
        deferred_acceptances: Default::default(),
        fresh_approver_memberships: Default::default(),
        fresh_mints: Default::default(),
        preparation_fault: None,
    };
    let mut candidate = bridge.snapshot().unwrap();
    candidate
        .protected
        .push(generation(proof.clone(), row.id.clone(), false, None));
    candidate.requests.push(row);
    bridge.persist_authenticated(candidate.clone()).unwrap();
    assert!(bridge
        .final_effect(&proof.id.to_hex(), &proof.id.to_hex(), || panic!(
            "inbound request is not publishable"
        ))
        .is_err());
    let reply = nostr_handshake::prepare_with_keys(
        &local,
        &peer.public_key(),
        &HandshakeMessage::CorrelatedDecision {
            original_request: proof.clone(),
            decision: PeerDecision::Accept {
                invite_code: "fixture".into(),
            },
        },
    )
    .unwrap();
    candidate.protected[0].terminal = Some(Terminal::Accepted);
    candidate.protected[0].decision_id = Some(reply.id.to_hex());
    candidate.protected[0].outbox = Some(reply.clone());
    candidate.protected[0].notify = true;
    candidate.requests[0].state = PendingState::Approved;
    bridge.persist_authenticated(candidate.clone()).unwrap();
    let effects = Cell::new(0);
    time.set(origin + REQUEST_HORIZON);
    bridge
        .final_effect(&proof.id.to_hex(), &reply.id.to_hex(), || {
            effects.set(effects.get() + 1);
            Ok(())
        })
        .unwrap();
    time.set(origin + REQUEST_HORIZON + 1);
    assert!(bridge
        .final_effect(&proof.id.to_hex(), &reply.id.to_hex(), || {
            effects.set(effects.get() + 1);
            Ok(())
        })
        .is_err());
    assert_eq!(effects.get(), 1);
    assert_eq!(bridge.snapshot().unwrap().protected[0].outbox, Some(reply));
    drop(bridge);
    // Recover actual encrypted bytes against the same independent fixture anchor.
    let (_store, snapshot) = storage::ProtectedStore::recover(dir.path(), key, &mut fence).unwrap();
    let restored = snapshot_mapping::from_snapshot(snapshot, &public).unwrap();
    assert_eq!(
        serde_json::to_value(restored).unwrap(),
        serde_json::to_value(candidate).unwrap()
    );
}

#[test]
fn reconciliation_cannot_smuggle_new_rows_or_change_the_decision() {
    use nostr_sdk::prelude::*;
    let local = Keys::generate();
    let peer = Keys::generate();
    let payload = RequestPayload {
        from_did: "did:key:local".into(),
        name: None,
        message: None,
        version: "fixture".into(),
    };
    let proof = nostr_handshake::prepare_with_keys(
        &local,
        &peer.public_key(),
        &HandshakeMessage::CorrelatedRequest {
            request: payload,
            command: None,
        },
    )
    .unwrap();
    let mut old = PendingRequestsFile::default();
    let mut record = generation(proof.clone(), "row".into(), true, None);
    record.terminal = Some(Terminal::Accepting);
    record.decision_id = Some("a".repeat(64));
    old.protected.push(record);
    old.requests.push(PendingPeerRequest {
        id: "row".into(),
        from_nostr_pubkey: peer.public_key().to_hex(),
        from_nostr_npub: peer.public_key().to_bech32().unwrap(),
        from_did: String::new(),
        from_name: None,
        message: None,
        received_at: "unchanged".into(),
        state: PendingState::Sent,
        outbound: true,
        source_event_id: Some(proof.id.to_hex()),
    });
    let mut next = old.clone();
    next.protected[0].terminal = Some(Terminal::Accepted);
    next.requests[0].from_did = "did:key:peer".into();
    next.requests[0].state = PendingState::Approved;
    assert!(acceptance_reconciliation(&old, &next).unwrap());
    for mutation in 0..4 {
        let mut bad = next.clone();
        match mutation {
            0 => bad.requests.push(bad.requests[0].clone()),
            1 => bad.protected[0].decision_id = Some("b".repeat(64)),
            2 => bad.requests[0].message = Some("changed".into()),
            _ => bad.requests[0].from_did.clear(),
        }
        assert!(acceptance_reconciliation(&old, &bad).is_err());
    }
}
#[test]
fn recovered_clock_preserves_uncertainty_when_pending_recovery_raises_floor() {
    use crate::federation::clock_fence::{ClockSample, Fault, QualifiedClock, Watermark};
    use std::time::Duration;
    struct Uncertain;
    impl QualifiedClock for Uncertain {
        fn recover(&mut self, _: Watermark) -> std::result::Result<ClockSample, Fault> {
            unreachable!()
        }
        fn sample(&mut self) -> std::result::Result<ClockSample, Fault> {
            unreachable!()
        }
        fn uncertainty(&self, _: &ClockSample) -> std::result::Result<Duration, Fault> {
            Ok(Duration::from_millis(100))
        }
    }
    let initial = ClockSample {
        wall: Duration::from_millis(1_001_050),
        monotonic: Duration::from_secs(10),
        domain: [7; 16],
    };
    let mut clock = RecoveredClock {
        clock: Uncertain,
        initial: Some(initial),
    };
    assert_eq!(
        clock.uncertainty(&initial).unwrap(),
        Duration::from_millis(100)
    );
    assert!(matches!(
        clock.recover(Watermark::from_seconds(1001)),
        Err(Fault::RecoveryBelowWatermark)
    ));
    assert!(matches!(
        clock.recover(Watermark::from_seconds(1001)),
        Err(Fault::Frozen)
    ));
}

#[test]
fn one_shot_deferred_then_expired_never_consumes_or_invokes_the_effect() {
    use std::cell::Cell;
    struct Clock(Rc<Cell<u64>>);
    impl QualifiedClock for Clock {
        fn recover(&mut self, _: Watermark) -> std::result::Result<ClockSample, Fault> {
            self.sample()
        }
        fn sample(&mut self) -> std::result::Result<ClockSample, Fault> {
            Ok(ClockSample {
                wall: Duration::from_secs(self.0.get()),
                monotonic: Duration::from_secs(self.0.get()),
                domain: [7; 16],
            })
        }
    }
    struct Floor(Watermark);
    impl DurableFence for Floor {
        fn recover(&mut self) -> std::result::Result<Watermark, Fault> {
            Ok(self.0)
        }
        fn compare_and_commit(
            &mut self,
            old: Watermark,
            next: Watermark,
        ) -> std::result::Result<Watermark, Fault> {
            assert_eq!(old, self.0);
            self.0 = next;
            Ok(next)
        }
    }
    let horizon = OriginalHorizon::from_signed_origin(1000).unwrap();
    let time = Rc::new(Cell::new(1000));
    let mut clock =
        ClockFence::recover(Clock(time.clone()), Floor(Watermark::from_seconds(1000))).unwrap();
    let mut fresh = std::collections::HashSet::from(["request".to_owned()]);
    clock.fixture_defer_sample_after(1);
    let error = one_shot(
        &mut clock,
        &mut fresh,
        "request",
        horizon,
        || -> Result<()> { panic!("deferred callback") },
    )
    .unwrap_err();
    assert!(error.is::<DeferredEffect>());
    assert!(fresh.contains("request"));
    time.set(horizon.horizon() + 1);
    let error = one_shot(
        &mut clock,
        &mut fresh,
        "request",
        horizon,
        || -> Result<()> { panic!("expired callback") },
    )
    .unwrap_err();
    assert!(error.to_string().contains("Expired"));
    assert!(fresh.contains("request"));
    assert_eq!(clock.durable_watermark().seconds(), 1000);
}
