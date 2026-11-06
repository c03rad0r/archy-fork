//! Real protected-file/Unix-socket and isolated crash-process tests. Synthetic
//! authenticated issuer observations test mechanics, never platform qualification.
use super::super::service::{AuthorityService, AuthorityStore, Session};
use super::*;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

fn binding() -> Binding {
    Binding {
        local_identity: [1; 32],
        incarnation: [2; 32],
        reader_schema: PROTECTED_SCHEMA,
        writer_schema: PROTECTED_SCHEMA,
    }
}
fn delegation(wake: bool) -> IssuerDelegation {
    IssuerDelegation {
        id: [3; 32],
        allow_wake: wake,
        max_awake: Duration::from_secs(60),
        characterized: None,
        allow_refresh: false,
    }
}
fn dir() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}
fn now() -> Observation {
    super::super::super::read_observation().unwrap()
}
fn peer() -> PeerIdentity {
    PeerIdentity {
        pid: unsafe { libc::getpid() },
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
    }
}
fn pair() -> (OwnedFd, OwnedFd) {
    let mut f = [-1; 2];
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                f.as_mut_ptr(),
            )
        },
        0
    );
    unsafe { (OwnedFd::from_raw_fd(f[0]), OwnedFd::from_raw_fd(f[1])) }
}
fn epoch(d: &tempfile::TempDir, wake: bool) -> EpochStore {
    EpochStore::provision(d.path(), [8; 32], binding(), delegation(wake)).unwrap()
}
fn recovered(d: &tempfile::TempDir, wake: bool) -> Result<EpochStore> {
    EpochStore::recover(d.path(), [8; 32], binding(), delegation(wake))
}
fn receipt(c: EpochChallenge) -> EpochAuthorization {
    let o = now();
    EpochAuthorization {
        version: EPOCH_VERSION,
        expires_at: o.before.checked_add(c.max_awake).unwrap(),
        reference_wall: o.wall,
        raw_anchor: None,
        recovery: ExplicitRecovery {
            domain: c.domain,
            boot_id: c.boot_id,
            wall: o.wall,
            monotonic: o.before,
            max_bracket: Duration::from_secs(1),
            uncertainty: Duration::ZERO,
            max_elapsed_error_ppb: 0,
        },
        challenge: c,
    }
}
fn active(d: &tempfile::TempDir) -> (EpochStore, [u8; 16]) {
    let mut e = epoch(d, true);
    e.restart(&now()).unwrap();
    let a = receipt(e.begin([4; 32]).unwrap());
    let domain = a.recovery.domain;
    e.accept(&a, &now(), 0).unwrap();
    e.consume([4; 32]).unwrap();
    e.activate([4; 32], a, &now()).unwrap();
    (e, domain)
}
fn service(a: &tempfile::TempDir, e: &tempfile::TempDir) -> AuthorityService {
    AuthorityService::with_epoch_store(
        AuthorityStore::provision(a.path(), [9; 32], binding()).unwrap(),
        epoch(e, true),
    )
    .unwrap()
}
fn app_session() -> (OwnedFd, Session) {
    let (client, server) = pair();
    (client, Session::fixture(server, peer(), binding()).unwrap())
}
fn authorize(service: &mut AuthorityService, session: &Session) -> [u8; 16] {
    let (server, issuer) = pair();
    let worker = thread::spawn(move || {
        let end = deadline().unwrap();
        let challenge: EpochChallenge =
            serde_json::from_slice(&receive_packet(&issuer, end).unwrap()).unwrap();
        let a = receipt(challenge);
        let domain = a.recovery.domain;
        send_packet(&issuer, &serde_json::to_vec(&a).unwrap(), end).unwrap();
        domain
    });
    service
        .authorize_epoch_recovery(server, peer(), session)
        .unwrap();
    worker.join().unwrap()
}
fn recover_app(service: &mut AuthorityService, session: &Session) {
    assert!(matches!(
        service
            .execute_fixture(
                session.fixture_owner(),
                Operation::Recover {
                    minimum: 0,
                    observation: now()
                }
            )
            .unwrap(),
        Reply::EpochClock { .. }
    ));
}
fn anchor(rev: u64) -> Anchor {
    Anchor {
        incarnation: binding().incarnation,
        revision: rev,
        watermark: 1,
        digest: [5; 32],
    }
}

#[test]
fn epoch_domain_matches_automatic_python_issuer_vector() {
    assert_eq!(
        epoch_domain(&binding(), [3; 32], 1, [6; 16]),
        [
            0x51, 0x3a, 0xe7, 0xb6, 0x23, 0x96, 0xde, 0xdc, 0x13, 0xf0, 0xf7, 0x62, 0x03, 0x23,
            0x6b, 0x2c
        ]
    );
}

#[test]
fn epoch_expiry_is_bound_to_issuer_context_and_owner_rejects_extensions_or_overflow() {
    for mutation in 0..4 {
        let d = dir();
        let mut e = epoch(&d, true);
        e.restart(&now()).unwrap();
        let mut a = receipt(e.begin([4; 32]).unwrap());
        match mutation {
            0 => a.expires_at += Duration::from_nanos(1),
            1 => a.challenge.max_awake += Duration::from_nanos(1),
            2 => a.version = 1,
            _ => a.expires_at = Duration::ZERO,
        }
        assert!(e.accept(&a, &now(), 0).is_err());
        assert!(e.begin([4; 32]).is_err());
    }
    let d = dir();
    let mut limits = delegation(true);
    limits.max_awake = Duration::MAX;
    let mut e = EpochStore::provision(d.path(), [8; 32], binding(), limits).unwrap();
    e.restart(&now()).unwrap();
    let c = e.begin([4; 32]).unwrap();
    let mut bounded = c.clone();
    bounded.max_awake = Duration::from_secs(1);
    let mut a = receipt(bounded);
    a.challenge = c;
    a.expires_at = Duration::MAX;
    assert!(e.accept(&a, &now(), 0).is_err());
}

#[test]
fn epoch_v1_journal_only_upgrades_by_consuming_generation_before_v2_challenge() {
    let d = dir();
    let mut e = epoch(&d, true);
    e.restart(&now()).unwrap();
    let identity = e.identity();
    let generation = e.record.epoch;
    let mut legacy = e.record.clone();
    legacy.version = 1;
    e.persist(legacy).unwrap();
    drop(e);
    let mut e = recovered(&d, true).unwrap();
    assert!(e.begin([4; 32]).is_err());
    e.restart(&now()).unwrap();
    let challenge = e.begin([4; 32]).unwrap();
    assert_eq!(e.identity(), identity);
    assert_eq!(e.record.version, EPOCH_RECORD_VERSION);
    assert_eq!(challenge.version, EPOCH_VERSION);
    assert_eq!(challenge.epoch, generation + 1);
    assert_eq!(challenge.max_awake, delegation(true).max_awake);
}

#[test]
fn epoch_owner_expiry_is_exclusive_even_for_a_well_formed_boundary_observation() {
    let d = dir();
    let (mut e, domain) = active(&d);
    let (_, r, _) = e.active.as_ref().unwrap();
    let r = r.recovery.clone();
    let expiry = r.monotonic + delegation(true).max_awake;
    let at = expiry - Duration::from_nanos(1);
    let early = Observation {
        raw: None,
        platform: super::super::super::Platform::Linux,
        wall: r.wall + (at - r.monotonic),
        before: at,
        after: at,
        boot_id: Some(r.boot_id),
    };
    e.sample([4; 32], domain, &early).unwrap();
    let expired = Observation {
        wall: early.wall + Duration::from_nanos(1),
        before: expiry,
        after: expiry,
        ..early
    };
    assert!(e.sample([4; 32], domain, &expired).is_err());
}

#[test]
fn epoch_socket_shutdown_revokes_cached_local_samples_even_with_server_alias_retained() {
    let a = dir();
    let e = dir();
    let mut owner = service(&a, &e);
    let (client, mut session) = app_session();
    let _alias = session.duplicate_fixture_fd();
    authorize(&mut owner, &session);
    let (revoke_tx, revoke_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        owner.serve_one(&mut session).unwrap();
        revoke_rx.recv().unwrap();
        owner.revoke_for_sleep().unwrap();
        done_tx.send(()).unwrap();
    });
    let channel = Rc::new(RefCell::new(Channel {
        fd: client,
        peer: peer(),
        binding: binding(),
        session: [25; 32],
        sequence: 0,
        poisoned: false,
    }));
    let mut clock = IndependentRecovery {
        channel: Rc::clone(&channel),
        attempted: false,
        domain: None,
        recovery: None,
        last_monotonic: None,
        require_live_epoch: true,
        epoch_authorization: None,
        last_live_check: Cell::new(None),
        boottime_reader: monotonic_now,
        model_reader: super::super::super::read_observation,
        last_raw_check: Cell::new(None),
        last_sample_raw: None,
    };
    let mut fence = IndependentFence {
        channel,
        reserved: None,
    };
    let domain = clock.recover(Watermark::from_seconds(0), &now()).unwrap();
    clock.qualify_sample(&now(), domain).unwrap(); // Owner is waiting, no sample RPC.
    revoke_tx.send(()).unwrap();
    done_rx.recv().unwrap();
    worker.join().unwrap();
    assert_eq!(clock.qualify_sample(&now(), domain), Err(Fault::Frozen));
    assert!(clock.recovered_wall(&now()).is_err());
    assert!(clock.uncertainty(&now()).is_err());
    assert!(fence.load().is_err());
}

#[test]
fn epoch_pin_preserves_anchor_but_refuses_legacy_restart_and_reset_journal() {
    let a = dir();
    let e = dir();
    let mut legacy =
        AuthorityService::new(AuthorityStore::provision(a.path(), [9; 32], binding()).unwrap());
    legacy
        .execute_fixture([4; 32], Operation::Preflight { next: anchor(1) })
        .unwrap();
    legacy
        .execute_fixture(
            [4; 32],
            Operation::CompareAndAdvance {
                expected: None,
                next: anchor(1),
            },
        )
        .unwrap();
    drop(legacy);
    let mut owner = AuthorityService::with_epoch_store(
        AuthorityStore::recover(a.path(), [9; 32], binding()).unwrap(),
        epoch(&e, true),
    )
    .unwrap();
    assert!(
        matches!(owner.execute_fixture([4;32],Operation::Load).unwrap(),Reply::Loaded{anchor:Some(value)} if value==anchor(1))
    );
    drop(owner);
    let mut downgraded =
        AuthorityService::new(AuthorityStore::recover(a.path(), [9; 32], binding()).unwrap());
    assert!(downgraded
        .execute_fixture([4; 32], Operation::Load)
        .is_err());
    let (fd, _issuer) = pair();
    assert!(downgraded.authorize_recovery(fd, peer()).is_err());
    drop(downgraded);
    let substituted = dir();
    assert!(AuthorityService::with_epoch_store(
        AuthorityStore::recover(a.path(), [9; 32], binding()).unwrap(),
        epoch(&substituted, true)
    )
    .is_err());
    let mut owner = AuthorityService::with_epoch_store(
        AuthorityStore::recover(a.path(), [9; 32], binding()).unwrap(),
        recovered(&e, true).unwrap(),
    )
    .unwrap();
    assert!(owner
        .execute_fixture([4; 32], Operation::Preflight { next: anchor(2) })
        .is_err());
}

#[test]
fn epoch_real_application_wire_serializes_sample_preflight_and_revoked_commit() {
    let a = dir();
    let e = dir();
    let mut owner = service(&a, &e);
    let (client, mut session) = app_session();
    let domain = authorize(&mut owner, &session);
    let worker = thread::spawn(move || {
        for _ in 0..3 {
            owner.serve_one(&mut session).unwrap();
        }
        assert!(owner.revoke_for_sleep().is_err()); // Preserve outstanding reservation.
        assert!(owner.serve_one(&mut session).is_err());
    });
    let mut client = Channel {
        fd: client,
        peer: peer(),
        binding: binding(),
        session: [21; 32],
        sequence: 0,
        poisoned: false,
    };
    client
        .transact(
            Operation::Recover {
                minimum: 0,
                observation: now(),
            },
            |reply| match reply {
                Reply::EpochClock { authorization } => {
                    assert_eq!(authorization.recovery.domain, domain);
                    Ok(())
                }
                _ => anyhow::bail!("unexpected recovery reply"),
            },
        )
        .unwrap();
    client
        .transact(Operation::EpochSample { domain }, |reply| match reply {
            Reply::EpochSample {
                domain: returned,
                observation,
                ..
            } => {
                assert_eq!(returned, domain);
                assert!(observation.after >= observation.before);
                Ok(())
            }
            _ => anyhow::bail!("unexpected sample reply"),
        })
        .unwrap();
    client
        .transact(
            Operation::Preflight { next: anchor(1) },
            |reply| match reply {
                Reply::Reserved { control_bytes, .. } => {
                    assert!(control_bytes >= 3 * SLOT_BYTES as u64);
                    Ok(())
                }
                _ => anyhow::bail!("unexpected preflight reply"),
            },
        )
        .unwrap();
    assert!(client
        .transact(
            Operation::CompareAndAdvance {
                expected: None,
                next: anchor(1)
            },
            |reply| match reply {
                Reply::Advanced { .. } => Ok(()),
                _ => anyhow::bail!("commit refused"),
            }
        )
        .is_err());
    assert!(client.poisoned);
    worker.join().unwrap();
}

#[test]
fn epoch_wrong_issuer_peer_refuses_before_consuming_an_appointment() {
    let a = dir();
    let e = dir();
    let mut owner = service(&a, &e);
    let (_client, session) = app_session();
    let (fd, _issuer) = pair();
    let mut wrong = peer();
    wrong.pid += 1;
    assert!(owner.authorize_epoch_recovery(fd, wrong, &session).is_err());
    authorize(&mut owner, &session);
    recover_app(&mut owner, &session);
}

#[test]
fn epoch_revocation_clock_read_failure_still_invalidates_all_in_memory_authority() {
    let a = dir();
    let e = dir();
    let mut owner = service(&a, &e);
    let (_client, session) = app_session();
    let domain = authorize(&mut owner, &session);
    recover_app(&mut owner, &session);
    assert!(owner.revoke_unavailable_clock_fixture().is_err());
    for operation in [
        Operation::EpochSample { domain },
        Operation::Preflight { next: anchor(1) },
        Operation::CompareAndAdvance {
            expected: None,
            next: anchor(1),
        },
    ] {
        assert!(owner
            .execute_fixture(session.fixture_owner(), operation)
            .is_err());
    }
    assert!(owner.require_fresh_wake_recovery().is_err());
}

#[test]
fn epoch_counter_exhaustion_never_wraps_or_reuses_a_domain() {
    let d = dir();
    let (mut e, domain) = active(&d);
    let mut last = e.record.clone();
    last.epoch = u64::MAX;
    e.persist(last).unwrap();
    assert!(e.revoke(&now()).is_err());
    assert!(e.sample([4; 32], domain, &now()).is_err());
    drop(e);
    let mut e = recovered(&d, true).unwrap();
    assert!(e.restart(&now()).is_err());
}

#[test]
fn epoch_real_issuer_transport_and_owner_sample_are_non_admitting_and_single_use() {
    let a = dir();
    let e = dir();
    let mut service = service(&a, &e);
    let (_client, session) = app_session();
    assert!(service
        .execute_fixture(
            session.fixture_owner(),
            Operation::Preflight { next: anchor(1) }
        )
        .is_err());
    let domain = authorize(&mut service, &session);
    recover_app(&mut service, &session);
    assert!(matches!(
        service
            .execute_fixture(session.fixture_owner(), Operation::EpochSample { domain })
            .unwrap(),
        Reply::EpochSample { .. }
    ));
    assert!(service
        .execute_fixture(
            session.fixture_owner(),
            Operation::Recover {
                minimum: 0,
                observation: now()
            }
        )
        .is_err());
    let (server, _issuer) = pair();
    assert!(service.authorize_recovery(server, peer()).is_err());
    service
        .execute_fixture(
            session.fixture_owner(),
            Operation::Preflight { next: anchor(1) },
        )
        .unwrap();
    service
        .execute_fixture(
            session.fixture_owner(),
            Operation::CompareAndAdvance {
                expected: None,
                next: anchor(1),
            },
        )
        .unwrap();
}

#[test]
fn epoch_revoke_refuses_sample_preflight_commit_and_fresh_wake_uses_new_session() {
    let a = dir();
    let e = dir();
    let mut service = service(&a, &e);
    let (_client, session) = app_session();
    let old = authorize(&mut service, &session);
    recover_app(&mut service, &session);
    service.revoke_for_sleep().unwrap();
    for operation in [
        Operation::EpochSample { domain: old },
        Operation::Preflight { next: anchor(1) },
        Operation::CompareAndAdvance {
            expected: None,
            next: anchor(1),
        },
    ] {
        assert!(service
            .execute_fixture(session.fixture_owner(), operation)
            .is_err());
    }
    service.require_fresh_wake_recovery().unwrap();
    let (_new_client, new_session) = app_session();
    let new = authorize(&mut service, &new_session);
    assert_ne!(old, new);
    recover_app(&mut service, &new_session);
    service
        .execute_fixture(
            new_session.fixture_owner(),
            Operation::EpochSample { domain: new },
        )
        .unwrap();
    assert!(service
        .execute_fixture(
            session.fixture_owner(),
            Operation::Preflight { next: anchor(1) }
        )
        .is_err());
}

#[test]
fn epoch_receipt_is_bound_to_appointed_application_not_first_old_socket() {
    let a = dir();
    let e = dir();
    let mut service = service(&a, &e);
    let (_client, session) = app_session();
    authorize(&mut service, &session);
    assert!(service
        .execute_fixture(
            [99; 32],
            Operation::Recover {
                minimum: 0,
                observation: now()
            }
        )
        .is_err());
    assert!(service
        .execute_fixture(
            session.fixture_owner(),
            Operation::Recover {
                minimum: 0,
                observation: now()
            }
        )
        .is_err());
}

#[test]
fn epoch_restart_never_restores_cached_active_clock_or_unconsumed_approval() {
    for active_before_crash in [false, true] {
        let a = dir();
        let e = dir();
        let mut owner = service(&a, &e);
        let (_client, session) = app_session();
        let domain = authorize(&mut owner, &session);
        if active_before_crash {
            recover_app(&mut owner, &session);
        }
        drop(owner);
        let mut owner = AuthorityService::with_epoch_store(
            AuthorityStore::recover(a.path(), [9; 32], binding()).unwrap(),
            recovered(&e, true).unwrap(),
        )
        .unwrap();
        assert!(owner
            .execute_fixture(session.fixture_owner(), Operation::EpochSample { domain })
            .is_err());
        assert!(owner
            .execute_fixture(
                session.fixture_owner(),
                Operation::Recover {
                    minimum: 0,
                    observation: now()
                }
            )
            .is_err());
        let (_next, new_session) = app_session();
        assert_ne!(authorize(&mut owner, &new_session), domain);
        recover_app(&mut owner, &new_session);
    }
}

#[test]
fn epoch_rejected_recovery_minimum_consumes_persistently_without_renewal() {
    let a = dir();
    let e = dir();
    let mut owner = service(&a, &e);
    let (_client, session) = app_session();
    authorize(&mut owner, &session);
    assert!(owner
        .execute_fixture(
            session.fixture_owner(),
            Operation::Recover {
                minimum: u64::MAX,
                observation: now()
            }
        )
        .is_err());
    assert!(owner
        .execute_fixture(
            session.fixture_owner(),
            Operation::Recover {
                minimum: 0,
                observation: now()
            }
        )
        .is_err());
    let (fd, _issuer) = pair();
    assert!(owner
        .authorize_epoch_recovery(fd, peer(), &session)
        .is_err());
}

#[test]
fn epoch_boot_only_delegation_cannot_be_upgraded_or_laundered_by_same_boot_restart() {
    let d = dir();
    let mut e = epoch(&d, false);
    e.restart(&now()).unwrap();
    e.revoke(&now()).unwrap();
    assert!(e.begin([4; 32]).is_err());
    e.resume(&now()).unwrap();
    assert!(e.begin([4; 32]).is_err());
    drop(e);
    assert!(recovered(&d, true).is_err());
    let mut e = recovered(&d, false).unwrap();
    e.restart(&now()).unwrap();
    assert!(e.begin([4; 32]).is_err());
}

#[test]
fn epoch_rejects_old_receipt_nonce_domain_boot_binding_pre_wake_and_stale_anchor() {
    for mutation in 0..9 {
        let d = dir();
        let mut e = epoch(&d, true);
        e.restart(&now()).unwrap();
        let old = receipt(e.begin([4; 32]).unwrap());
        e.revoke(&now()).unwrap();
        e.resume(&now()).unwrap();
        let mut a = receipt(e.begin([4; 32]).unwrap());
        match mutation {
            0 => a = old,
            1 => a.challenge.nonce = [99; 32],
            2 => a.recovery.domain = old.recovery.domain,
            3 => a.recovery.boot_id = [99; 16],
            4 => a.challenge.binding.incarnation = [99; 32],
            5 => {
                a.recovery.monotonic = e
                    .record
                    .not_before
                    .checked_sub(Duration::from_nanos(1))
                    .unwrap()
            }
            6 => a.version += 1,
            7 => a.challenge.application_owner = [99; 32],
            _ => a.reference_wall = Duration::ZERO,
        }
        assert!(e.accept(&a, &now(), 0).is_err(), "mutation {mutation}");
        assert!(e.begin([4; 32]).is_err());
        assert!(e.accept(&a, &now(), 0).is_err());
    }
    let d = dir();
    let mut e = epoch(&d, true);
    e.restart(&now()).unwrap();
    let a = receipt(e.begin([4; 32]).unwrap());
    let mut later = now();
    later.before += IO_BUDGET;
    later.after += IO_BUDGET;
    later.wall += IO_BUDGET;
    assert!(e.accept(&a, &later, 0).is_err());
}

#[test]
fn epoch_uncertainty_floor_bracket_regression_and_awake_lifetime_still_fail_closed() {
    for mutation in 0..5 {
        let d = dir();
        let (mut e, domain) = active(&d);
        let mut observation = now();
        match mutation {
            0 => observation.after += Duration::from_secs(2),
            1 => {
                observation.before = Duration::ZERO;
                observation.after = Duration::ZERO;
            }
            2 => {
                observation.before += Duration::from_secs(61);
                observation.after += Duration::from_secs(61);
                observation.wall += Duration::from_secs(61);
            }
            3 => observation.wall += Duration::from_secs(301),
            _ => observation.boot_id = Some([99; 16]),
        }
        assert!(e.sample([4; 32], domain, &observation).is_err());
        assert!(e.sample([4; 32], domain, &now()).is_err());
    }
    let d = dir();
    let mut e = epoch(&d, true);
    e.restart(&now()).unwrap();
    let a = receipt(e.begin([4; 32]).unwrap());
    assert!(e.accept(&a, &now(), u64::MAX).is_err());
}

#[test]
fn epoch_serialized_preflight_then_revocation_retains_uncertain_reservation_and_never_commits() {
    let a = dir();
    let e = dir();
    let mut service = service(&a, &e);
    let (_client, session) = app_session();
    authorize(&mut service, &session);
    recover_app(&mut service, &session);
    let owner = session.fixture_owner();
    let shared = Arc::new(Mutex::new(service));
    let first = Arc::clone(&shared);
    let second = Arc::clone(&shared);
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let preflight = thread::spawn(move || {
        let mut s = first.lock().unwrap();
        s.execute_fixture(owner, Operation::Preflight { next: anchor(1) })
            .unwrap();
        ready_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    ready_rx.recv().unwrap();
    let revoke = thread::spawn(move || second.lock().unwrap().revoke_for_sleep());
    release_tx.send(()).unwrap();
    preflight.join().unwrap();
    assert!(revoke.join().unwrap().is_err());
    let mut service = shared.lock().unwrap();
    assert!(service
        .execute_fixture(
            owner,
            Operation::CompareAndAdvance {
                expected: None,
                next: anchor(1)
            }
        )
        .is_err());
    assert!(service.require_fresh_wake_recovery().is_err());
    assert!(a.path().join(RESERVED).exists());
    drop(service);
    drop(shared);
    assert!(AuthorityStore::recover(a.path(), [9; 32], binding()).is_err());
}

#[test]
fn epoch_corrupt_missing_foreign_key_and_duplicate_owner_fail_without_reprovision() {
    let d = dir();
    let e = epoch(&d, true);
    assert!(recovered(&d, true).is_err());
    drop(e);
    assert!(EpochStore::recover(d.path(), [99; 32], binding(), delegation(true)).is_err());
    let p = d.path().join(CURRENT);
    let mut bytes = std::fs::read(&p).unwrap();
    bytes[30] ^= 1;
    std::fs::write(&p, &bytes).unwrap();
    assert!(recovered(&d, true).is_err());
    assert!(EpochStore::provision(d.path(), [8; 32], binding(), delegation(true)).is_err());
    std::fs::remove_file(&p).unwrap();
    assert!(recovered(&d, true).is_err());
}

#[test]
fn epoch_crash_cutpoints_during_authorization_and_consumption_never_resurrect_a_grant() {
    for stage in 0..3 {
        for point in 0..=6 {
            let d = dir();
            let mut e = epoch(&d, true);
            e.restart(&now()).unwrap();
            let a = receipt(e.begin([4; 32]).unwrap());
            if stage > 0 {
                e.accept(&a, &now(), 0).unwrap();
            }
            if stage > 1 {
                e.consume([4; 32]).unwrap();
            }
            e.crash_at = Some(point);
            let outcome = match stage {
                0 => e.accept(&a, &now(), 0),
                1 => e.consume([4; 32]),
                _ => e.activate([4; 32], a.clone(), &now()),
            };
            assert!(outcome.is_err());
            drop(e);
            if let Ok(mut e) = recovered(&d, true) {
                e.restart(&now()).unwrap();
                assert!(e.sample([4; 32], a.recovery.domain, &now()).is_err());
                assert!(e.consume([4; 32]).is_err());
                let _fresh = e.begin([4; 32]).unwrap();
                assert!(e.accept(&a, &now(), 0).is_err());
            }
        }
    }
}

#[test]
#[ignore = "invoked only by isolated epoch crash parent"]
fn epoch_crash_process_entry() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    let path = std::env::var("C01_EPOCH_CRASH_DIR").unwrap();
    let mut e =
        EpochStore::recover(Path::new(&path), [8; 32], binding(), delegation(true)).unwrap();
    e.crash_at = Some(
        std::env::var("C01_EPOCH_CRASH_POINT")
            .unwrap()
            .parse()
            .unwrap(),
    );
    e.hard_crash = true;
    e.revoke(&now()).unwrap();
    panic!("crash point not reached");
}

#[test]
fn epoch_actual_process_death_at_each_revocation_write_boundary_blocks_old_domain() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    for point in 0..=6 {
        let d = dir();
        let (e, domain) = active(&d);
        drop(e);
        let test = format!(
            "{}::epoch_crash_process_entry",
            module_path!()
                .strip_prefix("archipelago::")
                .unwrap_or(module_path!())
        );
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--ignored", "--test-threads=1"])
            .env("C01_EPOCH_CRASH_DIR", d.path())
            .env("C01_EPOCH_CRASH_POINT", point.to_string())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73), "point {point}");
        match recovered(&d, true) {
            Ok(mut e) => {
                e.restart(&now()).unwrap();
                assert!(e.sample([4; 32], domain, &now()).is_err());
            }
            Err(_) => assert!(d.path().join(RESERVED).exists()),
        }
    }
}
